//! Test peer for faults.py, compiled against `cargo build` artifacts; never part of the product. It speaks as one
//! disposable teammate (its machine.key, while that machine's daemon is stopped), sends bytes faults.py prepared on
//! the team protocol, and prints each frame the daemon answers with, one per line.
//!
//!     wire-probe <machine.key> <target endpoint id> <target ip:port> <bytes file> <seconds to listen> finish|open
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey, endpoint::presets};
use std::{error::Error, time::Duration};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let key: [u8; 32] = std::fs::read(&args[1])?.try_into().map_err(|_| "key length")?;
    let target: EndpointId = args[2].parse()?;
    let addr = EndpointAddr::new(target).with_ip_addr(args[3].parse()?);
    let data = std::fs::read(&args[4])?;
    let listen = Duration::from_secs(args[5].parse()?);
    let ep = Endpoint::builder(presets::Minimal).secret_key(SecretKey::from_bytes(&key)).bind().await?;
    let conn = tokio::time::timeout(Duration::from_secs(15), ep.connect(addr, b"tincan/1")).await??;
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(&data).await?;
    if args[6] == "finish" {
        send.finish()?;
    }
    let read = async {
        loop {
            let mut len = [0u8; 4];
            if let Err(e) = recv.read_exact(&mut len).await {
                return format!("{e}");
            }
            let mut body = vec![0; u32::from_be_bytes(len) as usize];
            if let Err(e) = recv.read_exact(&mut body).await {
                return format!("{e}");
            }
            println!("frame {}", String::from_utf8_lossy(&body));
        }
    };
    match tokio::time::timeout(listen, read).await {
        Ok(end) => println!("end {end}"),
        Err(_) => println!("end open"),
    }
    conn.close(0u32.into(), b"probe done");
    ep.close().await;
    Ok(())
}
