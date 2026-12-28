//! A web server for tests, on a thread: answers what a closure says.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
pub struct Asked {
    pub path: String,
    /// Names in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Asked {
    pub fn header(&self, name: &str) -> &str {
        self.headers.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
    }
}

/// Status, headers, body.
pub type Answer = (u16, Vec<(String, String)>, Vec<u8>);

pub struct Web {
    pub url: String,
    pub asked: Arc<Mutex<Vec<Asked>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

pub fn read_request(c: &mut TcpStream) -> Option<Asked> {
    let mut r = BufReader::new(c);
    let mut line = String::new();
    r.read_line(&mut line).ok().filter(|n| *n > 0)?;
    let path = line.split(' ').nth(1)?.to_string();
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        r.read_line(&mut line).ok()?;
        match line.trim().split_once(':') {
            Some((k, v)) => headers.push((k.to_lowercase(), v.trim().to_string())),
            None => break,
        }
    }
    let mut asked = Asked { path, headers, body: Vec::new() };
    let mut body = vec![0; asked.header("content-length").parse().unwrap_or(0)];
    r.read_exact(&mut body).ok()?;
    asked.body = body;
    Some(asked)
}

impl Web {
    pub fn raw(serve: impl Fn(TcpStream) + Send + Sync + 'static) -> Web {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let stop: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let (over, serve) = (stop.clone(), Arc::new(serve));
        std::thread::spawn(move || for c in listener.incoming().flatten() {
            if over.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            let serve = serve.clone();
            std::thread::spawn(move || serve(c));
        });
        Web { url, asked: Arc::default(), stop }
    }

    pub fn new(answer: impl Fn(&Asked) -> Answer + Send + Sync + 'static) -> Web {
        let asked: Arc<Mutex<Vec<Asked>>> = Arc::default();
        let kept = asked.clone();
        let mut web = Web::raw(move |mut c| {
            let Some(a) = read_request(&mut c) else { return };
            let (status, headers, body) = answer(&a);
            kept.lock().unwrap().push(a);
            let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
            for (k, v) in headers {
                head.push_str(&format!("{k}: {v}\r\n"));
            }
            let _ = c.write_all(head.as_bytes()).and_then(|_| c.write_all(b"\r\n")).and_then(|_| c.write_all(&body));
        });
        web.asked = asked;
        web
    }

    /// Nothing listens there any more.
    pub fn close(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = TcpStream::connect(self.url.trim_start_matches("http://").trim_end_matches('/'));
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        self.close();
    }
}
