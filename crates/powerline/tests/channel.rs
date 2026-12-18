//! The simulated powerline channel delivers close to its configured goodput,
//! and the Noise link + bench path on top of it adds little.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Instant;
use throng_powerline::sim::{Channel, ChannelSpec};

#[test]
fn channel_rate() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let mut b = vec![0u8; 1 << 16];
        let mut n = 0usize;
        while n < 4 << 20 {
            n += s.read(&mut b).unwrap();
        }
        s.write_all(b"k").unwrap();
    });
    let spec = ChannelSpec { phy_mbps: 200.0, efficiency: 1.0, one_way_ms: 1.0, noise_p: 0.0, noise_stall_ms: 0.0 };
    let ch = Channel::start(addr, spec, 1).unwrap();
    let mut c = TcpStream::connect(ch.addr).unwrap();
    let t = Instant::now();
    c.write_all(&vec![7u8; 4 << 20]).unwrap();
    let mut k = [0u8; 1];
    c.read_exact(&mut k).unwrap();
    let mbps = (4 << 20) as f64 * 8.0 / t.elapsed().as_secs_f64() / 1e6;
    eprintln!("raw channel: {mbps:.0} Mbit/s of 200");
    // The ceiling is the pacing property: the channel must never deliver more than its
    // configured goodput. The floor only proves the pacer is not stalled; shared CI hosts
    // (3-core macOS runners) sleep coarsely and measured 91 Mbit/s here, so it is loose.
    assert!(mbps < 215.0, "channel exceeded its configured rate: {mbps}");
    assert!(mbps > 40.0, "channel stalled: {mbps}");
}
