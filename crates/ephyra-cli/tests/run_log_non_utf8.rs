//! `ephyra visualize`'s run log: a run whose output holds a line that is not
//! UTF-8 must keep streaming the lines after it, and keep its exit status.

#![cfg(unix)]

use std::{
    io::{
        Read,
        Write,
    },
    net::{
        SocketAddr,
        TcpStream,
    },
    os::unix::fs::PermissionsExt,
    time::Duration,
};

use ephyra_cli::serve::{
    start,
    Options,
};

fn request(addr: SocketAddr, raw: &str) -> String {
    let raw = raw.replacen("\r\n", &format!("\r\nHost: {addr}\r\n"), 1);
    let mut stream = TcpStream::connect(addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(raw.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response.split("\r\n\r\n").nth(1).unwrap_or("").to_string()
}

#[test]
fn run_log_keeps_lines_after_a_non_utf8_line() {
    let dir = tempfile::tempdir().unwrap();
    let fake = dir.path().join("fake-cargo.sh");
    std::fs::write(
        &fake,
        "#!/bin/sh\nprintf 'before\\ncaf\\351\\nafter\\n'\nsleep 0.3\necho late\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let server = start(Options {
        dir: dir.path().to_path_buf(),
        port: 0,
        cargo: fake,
        ..Options::default()
    })
    .unwrap();
    let addr = server.addr();
    let body = "{}";
    request(
        addr,
        &format!(
            "POST /api/run HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ),
    );
    let mut log = serde_json::Value::Null;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(100));
        log = serde_json::from_str(&request(addr, "GET /api/run HTTP/1.1\r\n\r\n")).unwrap();
        if log["running"] == false {
            break;
        }
    }
    server.stop();
    assert_eq!(log["running"], false, "the run did not finish: {log}");
    let lines: Vec<&str> =
        log["lines"].as_array().unwrap().iter().filter_map(|l| l.as_str()).collect();
    assert!(lines.contains(&"before"), "{lines:?}");
    assert!(lines.contains(&"caf\u{FFFD}"), "lossy form of the bad line missing: {lines:?}");
    assert!(lines.contains(&"after"), "{lines:?}");
    assert!(lines.contains(&"late"), "{lines:?}");
    assert_eq!(log["status"], 0, "{log}");
}
