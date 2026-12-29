//! Вход: Authorization Code + PKCE, ответ приходит на 127.0.0.1.

use crate::api::{Api, TokenResponse, Tokens, unix_now};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use kamerton_core::{Error, Result};
use reqwest::Url;
use ring::rand::{SecureRandom, SystemRandom};
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

pub const CALLBACK: &str = "/callback";
/// Этот адрес пользователь регистрирует у себя. Порт при PKCE может быть любым.
pub const REGISTER_URI: &str = "http://127.0.0.1:8888/callback";
/// Столько живёт приёмник, пока ждём браузер.
pub const WAIT_LIMIT: Duration = Duration::from_secs(600);

const SCOPES: &str = "playlist-read-private playlist-read-collaborative playlist-modify-public playlist-modify-private \
user-library-read user-library-modify user-follow-read user-top-read user-read-recently-played";

/// Всё, что нужно для одной попытки входа.
#[derive(Clone)]
pub struct Attempt {
    pub client_id: String,
    pub port: u16,
    state: String,
    verifier: String,
}

fn random(bytes: usize) -> Result<String> {
    let mut buf = vec![0; bytes];
    SystemRandom::new().fill(&mut buf).map_err(|_| Error::Other("нет источника случайных чисел".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

impl Attempt {
    pub fn new(client_id: String, port: u16) -> Result<Self> {
        Ok(Self { client_id, port, state: random(24)?, verifier: random(48)? })
    }

    fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{CALLBACK}", self.port)
    }

    /// Страница входа Spotify.
    pub fn url(&self, accounts: &str) -> Result<String> {
        let params = [
            ("client_id", self.client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", &self.redirect_uri()),
            ("state", &self.state),
            ("scope", SCOPES),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge(&self.verifier)),
        ];
        Url::parse_with_params(&format!("{accounts}/authorize"), params)
            .map(Into::into)
            .map_err(|_| Error::Other("неверный адрес входа".into()))
    }

    /// Ждать браузер и обменять код на токены. Чужие запросы отклоняем и ждём дальше.
    pub async fn serve(&self, listener: &TcpListener, api: &Api) -> Result<Tokens> {
        loop {
            let (mut stream, _) = listener.accept().await.map_err(|e| Error::Other(format!("приёмник входа сломался: {e}")))?;
            let Ok(Some(target)) = timeout(Duration::from_secs(5), request_target(&mut stream)).await else {
                continue;
            };
            let Ok(url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
                continue;
            };
            if url.path() != CALLBACK {
                respond(&mut stream, "404 Not Found", "Здесь ничего нет.").await;
                continue;
            }
            let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
            if param("state").as_deref() != Some(self.state.as_str()) {
                respond(&mut stream, "400 Bad Request", "Эта ссылка не от этой попытки входа.").await;
                continue;
            }
            let result = match param("code") {
                Some(code) => self.exchange(api, &code).await,
                None => Err(Error::InvalidInput("Вход в браузере отменён. Попробуй ещё раз".into())),
            };
            match &result {
                Ok(_) => respond(&mut stream, "200 OK", "Готово. Возвращайся в Kamerton.").await,
                Err(_) => respond(&mut stream, "200 OK", "Войти не получилось. Подробности в Kamerton.").await,
            }
            return result;
        }
    }

    async fn exchange(&self, api: &Api, code: &str) -> Result<Tokens> {
        let redirect = self.redirect_uri();
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &redirect),
            ("client_id", &self.client_id),
            ("code_verifier", &self.verifier),
        ];
        match api.token_request(&form).await {
            Ok(TokenResponse { access_token, refresh_token: Some(refresh), expires_in }) => {
                Ok(Tokens { access: access_token, refresh, expires_at: unix_now() + expires_in.unwrap_or(3600) })
            }
            Ok(_) => Err(Error::ServiceChanged("Spotify не дал refresh-токен".into())),
            Err(Ok(code)) if code == "invalid_client" => {
                Err(Error::InvalidInput("Spotify не принял Client ID. Проверь, что скопировал его целиком".into()))
            }
            Err(Ok(code)) => Err(Error::InvalidInput(format!("Spotify не пустил: {code}. Попробуй ещё раз"))),
            Err(Err(e)) => Err(e),
        }
    }
}

/// Путь из первой строки запроса `GET /… HTTP/1.1`.
async fn request_target(stream: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut chunk = [0; 1024];
    while !data.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 || data.len() + n > 16 * 1024 {
            return None;
        }
        data.extend_from_slice(&chunk[..n]);
    }
    let line = std::str::from_utf8(data.split(|&b| b == b'\r').next()?).ok()?;
    line.strip_prefix("GET ")?.split(' ').next().filter(|t| t.starts_with('/')).map(str::to_owned)
}

async fn respond(stream: &mut TcpStream, status: &str, text: &str) {
    let body = format!("<!doctype html><meta charset=utf-8><title>Kamerton</title><p>{text}</p>");
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

#[cfg(test)]
mod tests {
    // Пример из RFC 7636, приложение B.
    #[test]
    fn pkce_challenge() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUHU1AOcmQm1-zANxEuDg";
        assert_eq!(super::challenge(verifier).len(), 43);
    }
}
