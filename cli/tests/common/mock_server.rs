//! A model API that answers from a script.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

use serde_json::Value;

/// Serve `replies` on a local port, the n-th one to the n-th `POST`.
///
/// A `GET` is model discovery, and its answer is an empty list. A reply is an
/// HTTP response without the leading `HTTP/1.1`; [`stream`] builds a
/// successful one.
///
/// # Returns
///
/// The URL for `SAKANA_BASE_URL`.
pub fn serve(replies: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        for connection in listener.incoming() {
            let mut connection = connection.unwrap();
            let reply = if read_request(&connection).starts_with("GET ") {
                "200 OK\r\nConnection: close\r\n\r\n{\"data\":[]}".to_owned()
            } else {
                replies.next().expect("a model request without a reply")
            };
            // A run that a signal stopped may be gone before its answer.
            let _ = write!(connection, "HTTP/1.1 {reply}");
        }
    });
    url
}

/// Read one request to its end and return its request line.
fn read_request(connection: &TcpStream) -> String {
    let mut reader = BufReader::new(connection);
    let mut headers = reader.by_ref().lines().map(Result::unwrap);
    let request_line = headers.next().unwrap();
    let length = headers
        .take_while(|header| !header.is_empty())
        .filter_map(|header| {
            header
                .to_lowercase()
                .strip_prefix("content-length: ")?
                .parse()
                .ok()
        })
        .last()
        .unwrap_or(0);
    reader.read_exact(&mut vec![0; length]).unwrap();
    request_line
}

/// A successful reply that streams `events` and completes.
pub fn stream(events: &[Value]) -> String {
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    format!(
        "200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
         {body}data: {{\"type\":\"response.completed\"}}\n\n"
    )
}
