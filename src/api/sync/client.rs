//! Ureq has a blocking API. Bound each call, permit one chunk in flight and
//! never forward the credential to a redirect or an environment proxy.
use super::*;
use serde::de::DeserializeOwned;
use std::io::Read;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::{Host, Url};

pub(super) fn endpoint(value: &str) -> Result<String> {
    let bad = || {
        ApiError::bad_request("Use the Grapho HTTPS origin, or an HTTP loopback IP for local testing. Leave out paths and credentials.")
    };
    let url = Url::parse(value).map_err(|_| bad())?;
    let loopback = match url.host() {
        Some(Host::Ipv4(addr)) => addr.is_loopback(),
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        _ => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
        || value.contains(['@', '\\'])
        || value.chars().any(char::is_control)
    {
        return Err(bad());
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) struct Client {
    agent: ureq::Agent,
    endpoint: String,
    token: String,
    pair: Option<Pair>,
    service: Arc<Service>,
    preview: bool,
}

impl Client {
    pub(super) fn new(state: &AppState, endpoint_url: &str, token: String) -> Result<Self> {
        if token.len() != 64 || !token.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(revoked());
        }
        Ok(Self {
            agent: ureq::AgentBuilder::new()
                .try_proxy_from_env(false)
                .redirects(0)
                .timeout_connect(Duration::from_secs(5))
                .timeout(Duration::from_secs(90))
                .build(),
            endpoint: endpoint(endpoint_url)?,
            token,
            pair: None,
            preview: true,
            service: state.sync.clone(),
        })
    }

    pub(super) fn connected(state: &AppState, pair: &Pair) -> Result<Self> {
        let token = state
            .secrets
            .get(pair.id)
            .ok_or_else(revoked)?
            .client_secret;
        let mut client = Self::new(state, pair.endpoint.as_deref().ok_or_else(invalid)?, token)?;
        client.bind(pair, false);
        Ok(client)
    }

    pub(super) fn bind(&mut self, pair: &Pair, preview: bool) {
        self.pair = Some(pair.clone());
        self.preview = preview;
    }

    async fn request(
        &self,
        action: &str,
        data: Vec<u8>,
        part: Option<(Uuid, &str, u64)>,
    ) -> Result<Vec<u8>> {
        let mut request = self
            .agent
            .post(&format!("{}/api/peer/{action}", self.endpoint))
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("X-Grapho-Protocol", PROTOCOL);
        if let Some(p) = &self.pair {
            if !self.preview && action != "revoke" {
                self.service.pair(p.id).await?.ready()?;
            }
            request = request
                .set("X-Grapho-Space", &p.remote_space.to_string())
                .set("X-Grapho-Instance", &p.instance.to_string())
                .set("X-Grapho-Target", &p.remote_instance.to_string())
                .set("X-Grapho-Pair", &p.id.to_string());
        }
        let limit = if let Some((ticket, key, offset)) = part {
            request = request
                .set("X-Grapho-Transfer", &ticket.to_string())
                .set("X-Grapho-Object", key)
                .set("X-Grapho-Offset", &offset.to_string());
            CHUNK
        } else {
            MAX_CONTROL
        };
        if data.len() > limit {
            return Err(invalid());
        }
        tokio::task::spawn_blocking(move || {
            let offline = || ApiError::bad_gateway("Peer offline or unreachable. Check its address, TLS certificate and proxy.");
            let res = match request.send_bytes(&data) {
                Ok(r) if r.status() == 200 => r,
                Err(ureq::Error::Status(401 | 403, _)) => return Err(revoked()),
                Err(ureq::Error::Status(409, _)) => return Err(changed()),
                Err(ureq::Error::Status(423, _)) => return Err(ApiError::conflict("Sync is paused on the other server. Resume it there.")),
                Err(ureq::Error::Status(422, _)) => return Err(ApiError::conflict("Check the other server's Space folder, file names, history and drawing limit in Storage.")),
                Err(ureq::Error::Status(400 | 404 | 426, _)) => return Err(invalid()),
                Ok(r) if (300..400).contains(&r.status()) => return Err(ApiError::bad_gateway("Peer redirected the request. Use its final HTTPS address.")),
                _ => return Err(offline()),
            };
            let mut out = vec![];
            res.into_reader().take(limit as u64 + 1).read_to_end(&mut out).map_err(|_| offline())?;
            if out.len() > limit { return Err(invalid()); }
            Ok(out)
        }).await.map_err(io_error)?
    }

    pub(super) async fn call<T: DeserializeOwned>(
        &self,
        action: &str,
        body: impl Serialize,
    ) -> Result<T> {
        let bytes = self
            .request(
                action,
                serde_json::to_vec(&body).map_err(|_| invalid())?,
                None,
            )
            .await?;
        serde_json::from_slice(&bytes).map_err(|_| invalid())
    }

    pub(super) async fn pull(
        &self,
        state: &AppState,
        p: &Pair,
        remote: &Summary,
        ids: &[Uuid],
    ) -> Result<Package> {
        let (ticket, offer): (Uuid, Offer) = self.call("pull", ids).await?;
        if offer.ids() != ids || !offer.matches(remote) {
            return Err(changed());
        }
        let receiver = state
            .store
            .sync_receive(p.space, p.remote_space, offer, &p.origin)
            .await
            .map_err(store_error)?;
        for (key, &size) in &receiver.missing {
            let mut file = tokio::fs::File::create_new(receiver.path(key).ok_or_else(invalid)?)
                .await
                .map_err(io_error)?;
            let mut offset = 0;
            while offset < size {
                let part = self
                    .request("get", vec![], Some((ticket, key, offset)))
                    .await?;
                if part.is_empty() || part.len() as u64 > size - offset {
                    return Err(invalid());
                }
                file.write_all(&part).await.map_err(io_error)?;
                offset += part.len() as u64;
            }
            file.flush().await.map_err(io_error)?;
        }
        receiver.finish().await.map_err(store_error)
    }

    pub(super) async fn push(
        &self,
        state: &AppState,
        p: &Pair,
        local: &Summary,
        ids: &[Uuid],
    ) -> Result<(Summary, Vec<Uuid>)> {
        let delta = state
            .store
            .sync_delta(p.space, &p.origin, ids)
            .await
            .map_err(store_error)?;
        if !delta.offer.matches(local) {
            return Err(changed());
        }
        let (ticket, missing): (Uuid, BTreeMap<String, u64>) =
            self.call("offer", &delta.offer).await?;
        for (key, size) in missing {
            if delta.offer.objects.get(&key) != Some(&size) {
                return Err(invalid());
            }
            let mut input = tokio::fs::File::open(delta.object(&key).ok_or_else(invalid)?)
                .await
                .map_err(io_error)?;
            let mut offset = 0;
            while offset < size {
                let mut part = vec![0; (size - offset).min(CHUNK as u64) as usize];
                input.read_exact(&mut part).await.map_err(io_error)?;
                let start = offset;
                offset += part.len() as u64;
                self.request("put", part, Some((ticket, &key, start)))
                    .await?;
            }
        }
        self.call("commit", ticket).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restrict_credentials_to_one_protected_origin() {
        for url in [
            "http://pi",
            "http://localhost",
            "http://127.0.0.1@pi",
            "http://[::2]",
            "https://user:pass@pi",
            "https://pi/site",
            "https://pi?token=x",
            "https://pi/#x",
            "file:///tmp",
            "http://pi\\@127.0.0.1",
            "http://10.0.0.1",
        ] {
            assert!(endpoint(url).is_err(), "{url}");
        }
        assert_eq!(endpoint("http://[::1]:8000/").unwrap(), "http://[::1]:8000");
        assert_eq!(endpoint("https://Pi:443").unwrap(), "https://pi");
    }
}
