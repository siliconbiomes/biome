use anyhow::{bail, Result};
use reqwest::{Client, Response};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;

#[derive(Clone)]
pub struct Api {
    pub http: Client,
    pub server: String,
    pub token: String,
}

impl Api {
    pub fn new(http: Client, server: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            http,
            server: server.into().trim_end_matches('/').to_string(),
            token: token.into(),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.server, path)
    }

    fn map_transport_err(&self, err: reqwest::Error) -> anyhow::Error {
        if err.is_connect() {
            anyhow::anyhow!(
                "could not connect to Biome server `{}`: {} (if running inside a sandbox, localhost/network access may be blocked — rerun outside the sandbox)",
                self.server,
                err
            )
        } else {
            err.into()
        }
    }

    pub async fn get(&self, path: &str) -> Result<Response> {
        self.http.get(self.url(path)).bearer_auth(&self.token).send().await.map_err(|e| self.map_transport_err(e))
    }

    pub async fn get_query(&self, path: &str, params: &[(&str, String)]) -> Result<Response> {
        self.http.get(self.url(path)).query(params).bearer_auth(&self.token).send().await.map_err(|e| self.map_transport_err(e))
    }

    pub async fn post<B: Serialize + ?Sized>(&self, path: &str, body: &B) -> Result<Response> {
        self.http.post(self.url(path)).bearer_auth(&self.token).json(body).send().await.map_err(|e| self.map_transport_err(e))
    }

    pub async fn put<B: Serialize + ?Sized>(&self, path: &str, body: &B) -> Result<Response> {
        self.http.put(self.url(path)).bearer_auth(&self.token).json(body).send().await.map_err(|e| self.map_transport_err(e))
    }

    pub async fn delete(&self, path: &str) -> Result<Response> {
        self.http.delete(self.url(path)).bearer_auth(&self.token).send().await.map_err(|e| self.map_transport_err(e))
    }

    pub async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(check_resp(self.get(path).await?).await?.json().await?)
    }

    pub async fn post_json<B: Serialize + ?Sized, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        Ok(check_resp(self.post(path, body).await?).await?.json().await?)
    }

    pub async fn put_json<B: Serialize + ?Sized, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        Ok(check_resp(self.put(path, body).await?).await?.json().await?)
    }

    pub async fn print_get(&self, path: &str) -> Result<()> {
        print_json_response(self.get(path).await?).await
    }

    pub async fn print_get_query(&self, path: &str, params: &[(&str, String)]) -> Result<()> {
        print_json_response(self.get_query(path, params).await?).await
    }

    pub async fn print_post<B: Serialize + ?Sized>(&self, path: &str, body: &B) -> Result<()> {
        print_json_response(self.post(path, body).await?).await
    }

    pub async fn print_put<B: Serialize + ?Sized>(&self, path: &str, body: &B) -> Result<()> {
        print_json_response(self.put(path, body).await?).await
    }

    pub async fn print_delete(&self, path: &str) -> Result<()> {
        print_json_response(self.delete(path).await?).await
    }
}

pub async fn check_resp(resp: Response) -> Result<Response> {
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("HTTP {}: {}", status, resp.text().await?);
    }
    Ok(resp)
}

pub async fn check_resp_ctx(resp: Response, ctx: &str) -> Result<Response> {
    if !resp.status().is_success() {
        let status = resp.status();
        bail!("{} (HTTP {}): {}", ctx, status, resp.text().await.unwrap_or_default());
    }
    Ok(resp)
}

pub fn write_stdout_line(s: &str) -> Result<bool> {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    match out.write_all(s.as_bytes()).and_then(|()| out.write_all(b"\n")) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub async fn print_json_response(resp: Response) -> Result<()> {
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("HTTP {}: {}", status, text);
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(val) => {
            let _ = write_stdout_line(&serde_json::to_string_pretty(&val)?)?;
        }
        Err(_) => {
            let _ = write_stdout_line(&text)?;
        }
    }
    Ok(())
}

pub fn print_json<T: Serialize + ?Sized>(val: &T) -> Result<()> {
    let _ = write_stdout_line(&serde_json::to_string_pretty(val)?)?;
    Ok(())
}
