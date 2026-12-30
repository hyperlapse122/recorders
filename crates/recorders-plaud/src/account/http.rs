use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use futures_channel::oneshot;
use futures_lite::future::or;
use recorders_core::{RecorderError, Result};
use zeroize::Zeroize;

/// The longest that one request may take, with everything around it.
const LIMIT: Duration = Duration::from_secs(30);
const MAX_REPLY: u64 = 1024 * 1024;

/// A request to the account service. It can carry the password or the token.
pub struct Request {
    /// `GET` or `POST`.
    pub method: &'static str,
    /// The complete address.
    pub url: String,
    /// The header fields.
    pub headers: Vec<(&'static str, String)>,
    /// The content, empty for `GET`.
    pub body: String,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.body.zeroize();
        for (_, value) in &mut self.headers {
            value.zeroize();
        }
    }
}

/// What the account service answered.
pub struct Response {
    /// The HTTP status.
    pub status: u16,
    /// The content.
    pub body: String,
}

impl Drop for Response {
    fn drop(&mut self) {
        self.body.zeroize();
    }
}

/// Sends one request and blocks. It must not follow redirects.
pub trait Http: Send + Sync {
    /// Fails only when no complete answer arrived.
    fn send(&self, request: &Request) -> Result<Response>;
}

/// Sends a request from a thread of its own, and gives up after a time limit.
pub(super) async fn send(http: &Arc<dyn Http>, request: Request) -> Result<Response> {
    let http = http.clone();
    let (sender, receiver) = oneshot::channel();
    std::thread::Builder::new()
        .name("recorder-account".into())
        .spawn(move || sender.send(http.send(&request)))
        .map_err(|error| RecorderError::Platform {
            reason: error.to_string(),
        })?;
    let failed = |reason: &str| {
        Err(RecorderError::Platform {
            reason: reason.into(),
        })
    };
    let answered = async {
        let answer = receiver.await;
        answer.unwrap_or_else(|_| failed("the request to the account service panicked"))
    };
    or(answered, async {
        async_io::Timer::after(LIMIT + Duration::from_secs(1)).await;
        failed("the account service did not answer")
    })
    .await
}

/// The real network.
pub(super) struct Network;

impl Http for Network {
    fn send(&self, request: &Request) -> Result<Response> {
        static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
        exchange(AGENT.get_or_init(|| agent(true)), request)
    }
}

fn agent(https_only: bool) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(https_only)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(LIMIT))
        .user_agent("recorders-plaud")
        .build()
        .into()
}

fn exchange(agent: &ureq::Agent, request: &Request) -> Result<Response> {
    // The error of the HTTP client can contain the address, which has the serial.
    let failed = |_| RecorderError::Platform {
        reason: "cannot reach the account service".into(),
    };
    let mut builder = ureq::http::Request::builder()
        .method(request.method)
        .uri(&request.url);
    for (name, value) in &request.headers {
        let value = ureq::http::HeaderValue::from_str(value);
        let mut value = value.map_err(|_| crate::invalid("the access token is damaged"))?;
        value.set_sensitive(*name == "Authorization");
        builder = builder.header(*name, value);
    }
    let built = builder
        .body(request.body.as_str())
        .map_err(|error| failed(error.into()))?;
    let mut response = agent.run(built).map_err(failed)?;
    let status = response.status().as_u16();
    let body = if response.status().is_success() {
        let body = response.body_mut().with_config().limit(MAX_REPLY);
        body.read_to_string().map_err(failed)?
    } else {
        String::new()
    };
    Ok(Response { status, body })
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };

    use super::*;

    /// Answers one request on the loopback interface.
    fn ask(answer: String, https_only: bool) -> (Result<Response>, Option<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = vec![0; 4096];
            let length = socket.read(&mut request).unwrap();
            // The client may hang up before the end.
            let _ = socket.write_all(answer.as_bytes());
            String::from_utf8_lossy(&request[..length]).into_owned()
        });
        let request = Request {
            method: "GET",
            url: format!("http://{address}/start"),
            headers: vec![("Authorization", "Bearer secret".into())],
            body: String::new(),
        };
        let response = exchange(&agent(https_only), &request);
        if https_only {
            // The server still waits, because nothing may arrive.
            return (response, None);
        }
        (response, Some(server.join().unwrap()))
    }

    #[test]
    fn sends_the_request_and_reads_the_reply() {
        let answer = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi".into();
        let (response, request) = ask(answer, false);
        let response = response.unwrap();
        assert_eq!((response.status, response.body.as_str()), (200, "hi"));
        let request = request.unwrap().to_lowercase();
        assert!(request.starts_with("get /start "), "{request}");
        assert!(request.contains("authorization: bearer secret"));
        assert!(request.contains("user-agent: recorders-plaud"));
    }

    #[test]
    fn does_not_follow_a_redirect() {
        let answer = "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:1/\r\n\
                      Content-Length: 0\r\n\r\n";
        let (response, _) = ask(answer.into(), false);
        assert_eq!(response.unwrap().status, 307);
    }

    #[test]
    fn refuses_an_oversized_reply() {
        let size = MAX_REPLY as usize + 1;
        let body = "a".repeat(size);
        let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\n{body}");
        let (response, _) = ask(answer, false);
        assert!(matches!(response, Err(RecorderError::Platform { .. })));
    }

    #[test]
    fn refuses_plain_http() {
        let (response, _) = ask("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n".into(), true);
        assert!(matches!(response, Err(RecorderError::Platform { .. })));
    }
}
