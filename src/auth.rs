use std::fmt;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{ACCEPT, HeaderMap, RETRY_AFTER, USER_AGENT};
use serde::Deserialize;

use crate::download::Client;
use crate::error::{Error, Result};

/// Default public Aurora Store token dispenser endpoint.
pub const DEFAULT_DISPENSER_URL: &str = "https://auroraoss.com/api/auth";

/// Default `User-Agent` header sent to the Aurora Store dispenser.
pub const DEFAULT_USER_AGENT: &str = "com.aurora.store-4.8.4-76";

const MAX_DISPENSER_BODY_BYTES: usize = 64 * 1024;

/// Credentials returned by an Aurora Store token dispenser.
#[derive(Clone, PartialEq, Eq)]
pub struct DispenserAuth {
    pub email: String,
    pub token: String,
}

impl fmt::Debug for DispenserAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DispenserAuth")
            .field("email", &self.email)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Deserialize)]
struct DispenserPayload {
    email: Option<String>,
    #[serde(
        alias = "auth",
        alias = "token",
        alias = "authToken",
        alias = "auth_token"
    )]
    auth_token: Option<String>,
}

/// Fetches anonymous credentials from the default public Aurora Store dispenser.
pub async fn fetch_public_dispenser_auth() -> Result<DispenserAuth> {
    Client::new()?.fetch_dispenser_auth().await
}

pub(crate) async fn fetch_dispenser_auth(
    client: &reqwest::Client,
    url: &str,
    user_agent: &str,
    timeout: Duration,
) -> Result<DispenserAuth> {
    let request = async {
        let mut resp = client
            .get(url)
            .header(USER_AGENT, user_agent)
            .header(ACCEPT, "application/json")
            .timeout(timeout)
            .send()
            .await
            .map_err(map_dispenser_reqwest_error)?;

        let status = resp.status();
        if status == StatusCode::FORBIDDEN {
            return Err(Error::DispenserBlocked);
        }
        if status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE {
            return Err(Error::RateLimited {
                status: status.as_u16(),
                retry_after: parse_retry_after(resp.headers()),
            });
        }
        if !status.is_success() {
            return Err(Error::DispenserStatus(status.as_u16()));
        }

        if let Some(len) = resp.content_length()
            && len > MAX_DISPENSER_BODY_BYTES as u64
        {
            return Err(Error::DispenserResponse(format!(
                "response body exceeded {MAX_DISPENSER_BODY_BYTES} bytes"
            )));
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(map_dispenser_reqwest_error)? {
            if buf.len().saturating_add(chunk.len()) > MAX_DISPENSER_BODY_BYTES {
                return Err(Error::DispenserResponse(format!(
                    "response body exceeded {MAX_DISPENSER_BODY_BYTES} bytes"
                )));
            }
            buf.extend_from_slice(&chunk);
        }

        let body = std::str::from_utf8(&buf).map_err(|_| {
            Error::DispenserResponse("response body was not valid UTF-8".to_string())
        })?;
        parse_dispenser_response(body)
    };

    tokio::time::timeout(timeout, request)
        .await
        .map_err(|_| Error::Timeout("dispenser request"))?
}

fn map_dispenser_reqwest_error(err: reqwest::Error) -> Error {
    if err.is_timeout() {
        Error::Timeout("dispenser request")
    } else {
        Error::Http(err)
    }
}

fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(Duration::from_secs)
}

fn parse_dispenser_response(body: &str) -> Result<DispenserAuth> {
    let payload: DispenserPayload = serde_json::from_str(body)
        .map_err(|e| Error::DispenserResponse(format!("failed to parse JSON: {e}")))?;

    let email = payload
        .email
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::DispenserResponse("missing or empty email field".to_string()))?;

    let token = payload
        .auth_token
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::DispenserResponse("missing or empty auth token field".to_string()))?;

    if !token.starts_with("ya29.") {
        return Err(Error::DispenserResponse(
            "auth token did not start with expected 'ya29.' prefix".to_string(),
        ));
    }

    Ok(DispenserAuth { email, token })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_http_once(response: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = socket.read(&mut req_buf).await;
            let _ = socket.write_all(&response).await;
            let _ = socket.shutdown().await;
        });
        format!("http://{addr}/api/auth")
    }

    #[test]
    fn dispenser_auth_debug_redacts_token() {
        let auth = DispenserAuth {
            email: "a@b.c".to_string(),
            token: "ya29.super-secret-token".to_string(),
        };
        let dbg = format!("{auth:?}");
        assert!(dbg.contains("a@b.c"));
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("super-secret-token"));
        assert!(!dbg.contains("ya29."));
    }

    #[test]
    fn dispenser_accepts_each_alias() {
        for key in ["auth", "token", "authToken", "auth_token"] {
            let body = format!(r#"{{"email":"a@b.c","{key}":"ya29.x"}}"#);
            let auth = parse_dispenser_response(&body)
                .unwrap_or_else(|e| panic!("alias {key} failed: {e}"));
            assert_eq!(auth.email, "a@b.c");
            assert_eq!(auth.token, "ya29.x");
        }
    }

    #[test]
    fn dispenser_rejects_bad_token_without_leaking_value() {
        let secret = "notatoken-secret-12345";
        let body = format!(r#"{{"email":"a@b.c","auth":"{secret}"}}"#);
        let err = parse_dispenser_response(&body).unwrap_err();
        assert!(matches!(err, Error::DispenserResponse(_)));
        let msg = err.to_string();
        assert!(msg.contains("ya29."));
        assert!(!msg.contains(secret));
    }

    #[test]
    fn dispenser_rejects_missing_or_blank_email_and_token() {
        for body in [
            r#"{"auth":"ya29.x"}"#,
            r#"{"email":"   ","auth":"ya29.x"}"#,
            r#"{"email":"a@b.c"}"#,
            r#"{"email":"a@b.c","auth":"   "}"#,
            "<html>nope</html>",
        ] {
            assert!(matches!(
                parse_dispenser_response(body),
                Err(Error::DispenserResponse(_))
            ));
        }
    }

    #[tokio::test]
    async fn fetch_dispenser_maps_status_codes_and_retry_after() {
        let client = reqwest::Client::new();
        let timeout = Duration::from_secs(5);

        let ok_body = r#"{"email":"u@e.co","auth":"ya29.abcdefg"}"#;
        let url = spawn_http_once(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ok_body}",
                ok_body.len()
            )
            .into_bytes(),
        )
        .await;
        let auth = fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, timeout)
            .await
            .unwrap();
        assert_eq!(auth.email, "u@e.co");
        assert_eq!(auth.token, "ya29.abcdefg");

        let url =
            spawn_http_once(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n".to_vec()).await;
        assert!(matches!(
            fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, timeout).await,
            Err(Error::DispenserBlocked)
        ));

        let url = spawn_http_once(
            b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 42\r\nContent-Length: 0\r\n\r\n"
                .to_vec(),
        )
        .await;
        assert!(matches!(
            fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, timeout).await,
            Err(Error::RateLimited {
                status: 429,
                retry_after: Some(d)
            }) if d == Duration::from_secs(42)
        ));

        let url = spawn_http_once(
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\r\n".to_vec(),
        )
        .await;
        assert!(matches!(
            fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, timeout).await,
            Err(Error::RateLimited {
                status: 503,
                retry_after: None
            })
        ));

        let url = spawn_http_once(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n".to_vec(),
        )
        .await;
        assert!(matches!(
            fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, timeout).await,
            Err(Error::DispenserStatus(500))
        ));
    }

    #[tokio::test]
    async fn fetch_dispenser_caps_oversized_response_body() {
        let client = reqwest::Client::new();
        let body = vec![b'a'; MAX_DISPENSER_BODY_BYTES + 1];
        let mut resp =
            format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()).into_bytes();
        resp.extend_from_slice(&body);

        let url = spawn_http_once(resp).await;
        let err = fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::DispenserResponse(_)));

        // Also verify streaming cap when Content-Length is absent.
        let mut streamed = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".to_vec();
        streamed.extend_from_slice(&body);
        let url = spawn_http_once(streamed).await;
        let err = fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, Error::DispenserResponse(_)));
    }

    #[tokio::test]
    async fn fetch_dispenser_enforces_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });

        let client = reqwest::Client::new();
        let url = format!("http://{addr}/api/auth");
        let err =
            fetch_dispenser_auth(&client, &url, DEFAULT_USER_AGENT, Duration::from_millis(50))
                .await
                .unwrap_err();
        assert!(matches!(err, Error::Timeout("dispenser request")));
    }

    /// Ignored by default because it calls the live public dispenser.
    #[tokio::test]
    #[ignore]
    async fn live_dispenser_returns_token() {
        let auth = fetch_public_dispenser_auth().await.unwrap();
        assert!(!auth.email.is_empty());
        assert!(auth.token.starts_with("ya29."));
    }
}
