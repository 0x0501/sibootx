//! SwiptermKit mirrors terminal listeners on iOS asynchronously. A TCP
//! connection sent back by the VPN comes from the virtual gateway in Linux.
//! Prove that our own bytes returned, even if the proxy accepts every dial.

use super::{TcpListener, TcpStream};
use crate::rt::time::{sleep, timeout};
use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn address(host: &str) -> io::Result<Ipv4Addr> {
    host.parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "not an IPv4 address"))
}

// Explicit ports also let swiptermd recognize an unconnected UDP listener.
fn bind<T>(open: impl Fn(u16) -> io::Result<T>) -> io::Result<T> {
    for _ in 0..8 {
        let port = 49152 + rand::random::<u16>() % 16384;
        if port == crate::device::session::PAIRING_PORT
            || port == 62078
            || port == crate::device::wireguard::ADDRESS.port()
        {
            continue;
        }
        match open(port) {
            Err(e) if e.kind() == io::ErrorKind::AddrInUse => continue,
            result => return result,
        }
    }
    Err(io::Error::new(io::ErrorKind::AddrInUse, "no free loopback probe port"))
}

pub async fn tcp_echo(host: &str, wait: Duration) -> io::Result<bool> {
    address(host)?;
    let listener = bind(TcpListener::bind_network)?;
    Ok(timeout(wait, round_trip(&listener, host, listener.port()))
        .await
        .unwrap_or(false))
}

async fn round_trip(listener: &TcpListener, host: &str, port: u16) -> bool {
    // Keep one port across retries. The host may still be copying the
    // listener when the first connect is refused or immediately closed.
    let token = rand::random::<[u8; 16]>();
    for delay in [30, 100, 200, 300, 400] {
        sleep(Duration::from_millis(delay)).await;
        let Ok(mut dial) = TcpStream::connect(host, port).await else {
            continue;
        };
        if dial.write_all(&token).await.is_err() {
            continue;
        }
        let returned = async {
            while let Ok(mut incoming) = listener.accept().await {
                let mut got = [0; 16];
                let read = timeout(Duration::from_millis(120), incoming.read_exact(&mut got)).await;
                if matches!(read, Ok(Ok(_))) && got == token {
                    return true;
                }
            }
            false
        };
        if matches!(timeout(Duration::from_millis(400), returned).await, Ok(true)) {
            return true;
        }
    }
    false
}

pub async fn udp_echo(host: &str, data: &[u8], wait: Duration) -> io::Result<bool> {
    let ip = address(host)?;
    let socket = bind(|port| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)))?;
    let port = socket.local_addr()?.port();
    socket.set_nonblocking(true)?;
    let probe = async {
        let mut buf = [0; 256];
        for delay in [30, 100, 200, 300] {
            sleep(Duration::from_millis(delay)).await;
            socket.send_to(data, (ip, port))?;
            for _ in 0..10 {
                match socket.recv_from(&mut buf) {
                    Ok((n, _)) if &buf[..n] == data => return Ok(true),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e),
                }
                sleep(Duration::from_millis(10)).await;
            }
        }
        Ok(false)
    };
    timeout(wait, probe).await.unwrap_or(Ok(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rt;

    // The host accepts the first connection before the mirror is ready.
    // A later one is relayed over a separate socket, as in SwiptermKit.
    #[test]
    fn delayed_mirror_returns_the_challenge() {
        use std::io::{Read, Write};
        use std::net;
        use std::thread;

        rt::block_on(async {
            let listener = bind(TcpListener::bind).unwrap();
            // Linux routes all of 127/8 locally. Dial a different address
            // from the one that connects back to the original listener.
            let host = if cfg!(target_os = "linux") {
                "127.0.0.2"
            } else {
                "127.0.0.1"
            };
            let target = listener.port();
            let mirror = net::TcpListener::bind((host, 0)).unwrap();
            let port = mirror.local_addr().unwrap().port();
            let forward = thread::spawn(move || {
                drop(mirror.accept().unwrap());
                let (mut dial, _) = mirror.accept().unwrap();
                let mut token = [0; 16];
                dial.read_exact(&mut token).unwrap();
                let mut incoming = net::TcpStream::connect(("127.0.0.1", target)).unwrap();
                incoming.write_all(&token[..5]).unwrap();
                thread::sleep(Duration::from_millis(10));
                incoming.write_all(&token[5..]).unwrap();
            });
            let probe = round_trip(&listener, host, port);
            assert!(timeout(Duration::from_secs(2), probe).await.unwrap());
            forward.join().unwrap();
        });
    }

    #[test]
    fn a_connect_and_an_unrelated_callback_do_not_prove_loopback() {
        rt::block_on(async {
            let listener = bind(TcpListener::bind).unwrap();
            let mirror = bind(TcpListener::bind).unwrap();
            let mut unrelated = TcpStream::connect("127.0.0.1", listener.port()).await.unwrap();
            unrelated.write_all(&[0; 16]).await.unwrap();
            let probe = round_trip(&listener, "127.0.0.1", mirror.port());
            assert!(!timeout(Duration::from_millis(650), probe).await.unwrap_or(false));
        });
    }
}
