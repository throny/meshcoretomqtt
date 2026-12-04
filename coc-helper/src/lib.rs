use std::{io, path::Path};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const MAX_SDU: usize = 558;
pub const SERVICE_UUID: &str = "1b5f6f02-6b56-485e-a350-613c4a5dc210";
pub const DISCOVERY_UUID: &str = "1b5f6f07-6b56-485e-a350-613c4a5dc210";

pub fn parse_descriptor(bytes: &[u8]) -> io::Result<(u16, u16)> {
    if bytes.len() != 8 || bytes[0] != 1 || bytes[1] != 2 || u16::from_le_bytes([bytes[6], bytes[7]]) as usize != MAX_SDU {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "discovery descriptor"));
    }
    let data = u16::from_le_bytes([bytes[2], bytes[3]]);
    let control = u16::from_le_bytes([bytes[4], bytes[5]]);
    if data != 0x80 || control != 0x81 { return Err(io::Error::new(io::ErrorKind::InvalidData, "channel PSMs")); }
    Ok((data, control))
}

pub fn security_ok(sec: bluer::l2cap::Security) -> bool {
    sec.level >= bluer::l2cap::SecurityLevel::High && sec.key_size == 16
}

pub fn peer_properties_ok(paired: bool, trusted: bool, bonded: bool, blocked: bool) -> bool {
    paired && trusted && bonded && !blocked
}

pub fn discovery_security_ok(flags: bluer::gatt::CharacteristicFlags) -> bool {
    flags.read && flags.encrypt_authenticated_read
}

pub async fn read_local_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let len = reader.read_u16_le().await? as usize;
    if len == 0 || len > MAX_SDU { return Err(io::Error::new(io::ErrorKind::InvalidData, "local SDU length")); }
    let mut frame = vec![0; len];
    reader.read_exact(&mut frame).await?;
    Ok(frame)
}

pub async fn write_local_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &[u8]) -> io::Result<()> {
    if frame.is_empty() || frame.len() > MAX_SDU { return Err(io::Error::new(io::ErrorKind::InvalidData, "local SDU length")); }
    writer.write_u16_le(frame.len() as u16).await?;
    writer.write_all(frame).await?;
    writer.flush().await
}

pub async fn read_descriptor(session: &bluer::Session, peer: &str, adapter_name: &str) -> Result<(bluer::Device, bluer::Address, bluer::AddressType, u16, u16), Box<dyn std::error::Error>> {
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let address: bluer::Address = peer.parse()?;
    let adapter = session.adapter(adapter_name)?;
    let device = adapter.device(address)?;

    // Read only existing properties. Reject before Connect; never call Pair or scan.
    let (paired, trusted, blocked) = (device.is_paired().await?, device.is_trusted().await?, device.is_blocked().await?);
    if !paired || !trusted || blocked { return Err("peer must already be Paired and Trusted and not Blocked".into()); }
    if device.remote_address().await? != address { return Err("resolved peer identity mismatch".into()); }
    let object_path = format!("/org/bluez/{adapter_name}/dev_{}", address.to_string().replace(':', "_").to_uppercase());
    let dbus = dbus::blocking::Connection::new_system()?;
    let proxy = dbus.with_proxy("org.bluez", object_path, std::time::Duration::from_secs(3));
    let bonded: bool = proxy.get("org.bluez.Device1", "Bonded")?;
    if !peer_properties_ok(paired, trusted, bonded, blocked) { return Err("peer must already be Bonded".into()); }
    let addr_type = device.address_type().await?;
    if !matches!(addr_type, bluer::AddressType::LePublic | bluer::AddressType::LeRandom) {
        return Err("resolved peer is not a LE address".into());
    }
    device.connect().await?;
    let discovery = async {
        let mut descriptor = None;
        for service in device.services().await? {
            if service.uuid().await?.to_string() != SERVICE_UUID { continue; }
            for characteristic in service.characteristics().await? {
                if characteristic.uuid().await?.to_string() != DISCOVERY_UUID { continue; }
                let flags = characteristic.flags().await?;
                if !discovery_security_ok(flags) {
                    return Err::<_, Box<dyn std::error::Error>>("discovery characteristic lacks authenticated encrypted read".into());
                }
                descriptor = Some(characteristic.read().await?);
            }
        }
        let bytes = descriptor.ok_or("secure CoC discovery characteristic missing")?;
        let (data_psm, control_psm) = parse_descriptor(&bytes)?;
        Ok::<_, Box<dyn std::error::Error>>((address, addr_type, data_psm, control_psm))
    }.await;
    match discovery {
        Ok((resolved, addr_type, data_psm, control_psm)) => Ok((device, resolved, addr_type, data_psm, control_psm)),
        Err(error) => { let _ = device.disconnect().await; Err(error) }
    }
}

pub async fn open_channel(peer: bluer::Address, peer_type: bluer::AddressType, psm: u16) -> io::Result<bluer::l2cap::SeqPacket> {
    use bluer::l2cap::{FlowControl, Security, SecurityLevel, SeqPacket, Socket, SocketAddr};
    let socket = Socket::<SeqPacket>::new_seq_packet()?;
    socket.set_flow_control(FlowControl::Le)?;
    socket.set_recv_mtu(MAX_SDU as u16)?;
    socket.set_security(Security { level: SecurityLevel::High, key_size: 16 })?;
    let channel = socket.connect(SocketAddr::new(peer, peer_type, psm)).await?;
    let remote = channel.peer_addr()?;
    if remote.addr != peer || remote.addr_type != peer_type || remote.psm != psm
        || !security_ok(channel.as_ref().security()?)
        || channel.send_mtu()? < MAX_SDU || channel.recv_mtu()? != MAX_SDU {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "CoC peer/security/MTU verification failed"));
    }
    Ok(channel)
}

pub async fn bridge_channel(local: tokio::net::UnixStream, channel: bluer::l2cap::SeqPacket) -> io::Result<()> {
    let channel = std::sync::Arc::new(channel);
    let (mut local_read, mut local_write) = local.into_split();
    let to_radio = async {
        loop {
            let frame = read_local_frame(&mut local_read).await?;
            if channel.send(&frame).await? != frame.len() { return Err(io::Error::new(io::ErrorKind::WriteZero, "short CoC send")); }
        }
        #[allow(unreachable_code)] Ok::<(), io::Error>(())
    };
    let from_radio = async {
        let mut frame = vec![0; MAX_SDU];
        loop {
            let len = channel.recv(&mut frame).await?;
            if len == 0 || len > MAX_SDU { return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid CoC SDU")); }
            write_local_frame(&mut local_write, &frame[..len]).await?;
        }
        #[allow(unreachable_code)] Ok::<(), io::Error>(())
    };
    tokio::select! {
        result = to_radio => result,
        result = from_radio => result,
    }
}

pub fn bind_local_socket(path: &Path) -> io::Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if path.exists() { return Err(io::Error::new(io::ErrorKind::AlreadyExists, "refusing existing IPC path")); }
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    if let Err(error) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        drop(listener);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    tokio::net::UnixListener::from_std(listener)
}

pub async fn accept_and_bridge(listener: tokio::net::UnixListener, channel: bluer::l2cap::SeqPacket) -> io::Result<()> {
    let (stream, _) = listener.accept().await?;
    bridge_channel(stream, channel).await
}

pub async fn run(peer: &str, adapter: &str, data_path: &Path, control_path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if data_path == control_path { return Err("data and control IPC paths must be distinct".into()); }
    let session = bluer::Session::new().await?;
    let (device, resolved, addr_type, data_psm, control_psm) = read_descriptor(&session, peer, adapter).await?;
    let result: Result<(), Box<dyn std::error::Error>> = async {
        let data = open_channel(resolved, addr_type, data_psm).await?;
        let control = open_channel(resolved, addr_type, control_psm).await?;
        let data_listener = bind_local_socket(data_path)?;
        let control_listener = match bind_local_socket(control_path) {
            Ok(listener) => listener,
            Err(error) => { let _ = std::fs::remove_file(data_path); return Err(error.into()); }
        };
        eprintln!("CoC helper ready (2 channels; payload logging disabled)");
        let result = tokio::try_join!(
            accept_and_bridge(data_listener, data),
            accept_and_bridge(control_listener, control),
        );
        let _ = std::fs::remove_file(data_path);
        let _ = std::fs::remove_file(control_path);
        result?;
        Ok::<(), Box<dyn std::error::Error>>(())
    }.await;
    let _ = device.disconnect().await;
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn descriptor_requires_version_two_channels_psms_and_sdu() {
        assert_eq!(parse_descriptor(&[1, 2, 0x80, 0, 0x81, 0, 0x2e, 2]).unwrap(), (0x80, 0x81));
        for bad in [vec![0; 8], vec![1, 1, 0x80, 0, 0, 0, 0x2e, 2], vec![1, 2, 0, 0, 0x81, 0, 0x2e, 2], vec![1, 2, 0x80, 0, 0x80, 0, 0x2e, 2], vec![1, 2, 0x80, 0, 0x81, 0, 0, 0]] {
            assert!(parse_descriptor(&bad).is_err());
        }
    }

    #[test]
    fn link_security_requires_high_level_and_16_byte_key() {
        assert!(security_ok(bluer::l2cap::Security { level: bluer::l2cap::SecurityLevel::High, key_size: 16 }));
        assert!(!security_ok(bluer::l2cap::Security { level: bluer::l2cap::SecurityLevel::Medium, key_size: 16 }));
        assert!(!security_ok(bluer::l2cap::Security { level: bluer::l2cap::SecurityLevel::High, key_size: 0 }));
    }

    #[test]
    fn peer_requires_all_existing_security_properties() {
        assert!(peer_properties_ok(true, true, true, false));
        assert!(!peer_properties_ok(false, true, true, false));
        assert!(!peer_properties_ok(true, false, true, false));
        assert!(!peer_properties_ok(true, true, false, false));
        assert!(!peer_properties_ok(true, true, true, true));
    }

    #[test]
    fn gatt_descriptor_must_advertise_authenticated_encrypted_read() {
        assert!(discovery_security_ok(bluer::gatt::CharacteristicFlags { read: true, encrypt_authenticated_read: true, ..Default::default() }));
        assert!(!discovery_security_ok(bluer::gatt::CharacteristicFlags { read: true, ..Default::default() }));
        assert!(!discovery_security_ok(bluer::gatt::CharacteristicFlags { encrypt_authenticated_read: true, ..Default::default() }));
    }

    #[tokio::test]
    async fn local_frame_is_bounded_and_exact_over_unix_pair() {
        let (mut a, mut b) = tokio::net::UnixStream::pair().unwrap();
        let task = tokio::spawn(async move { write_local_frame(&mut a, &[4, 5, 6]).await.unwrap() });
        assert_eq!(read_local_frame(&mut b).await.unwrap(), vec![4, 5, 6]);
        task.await.unwrap();
        drop(b);
        let (mut invalid_writer, mut invalid_reader) = tokio::net::UnixStream::pair().unwrap();
        invalid_writer.write_all(&559u16.to_le_bytes()).await.unwrap();
        assert!(read_local_frame(&mut invalid_reader).await.is_err());
    }

    #[tokio::test]
    async fn independent_local_channels_keep_control_live_when_data_stalls() {
        let (mut data_agent, data_peer) = tokio::net::UnixStream::pair().unwrap();
        let (mut ctl_agent, mut ctl_peer) = tokio::net::UnixStream::pair().unwrap();
        // A blocked data frame writer cannot own a mutex/global queue used by control.
        let stalled = tokio::spawn(async move {
            let frame = vec![7; MAX_SDU];
            loop { if write_local_frame(&mut data_agent, &frame).await.is_err() { break; } }
        });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        write_local_frame(&mut ctl_agent, &[1, 2, 3]).await.unwrap();
        assert_eq!(read_local_frame(&mut ctl_peer).await.unwrap(), vec![1, 2, 3]);
        stalled.abort();
        drop(data_peer);
    }

    #[tokio::test]
    async fn ipc_paths_are_private_and_existing_paths_are_never_removed_or_reused() {
        use std::{os::unix::fs::PermissionsExt, time::{SystemTime, UNIX_EPOCH}};
        let suffix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("observer-coc-{}-{suffix}.sock", std::process::id()));
        let listener = bind_local_socket(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(bind_local_socket(&path).is_err());
        drop(listener);
        std::fs::remove_file(path).unwrap();
    }
}
