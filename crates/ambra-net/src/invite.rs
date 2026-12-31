//! Short invite codes, such as `K7QM-2XPD`.
//!
//! A pairing link is too long to read out or type. The code stands in for one: it derives a key
//! pair, and the server leaves the link on the signaling relays as a note signed with that key and
//! encrypted to it. Whoever has the code finds the note and reads it; to anyone else, the relays
//! included, it's a random author's unreadable note that names neither Ambra nor the server.
//!
//! Notes can be guessed at offline, so deriving a key is deliberately slow (scrypt), and what a
//! code opens is a friend's access for one device, for a day at most.
use crate::{Result, signaling};
use futures_util::StreamExt;
use nostr::{nips::nip44, prelude::*};
use nostr_sdk::prelude::{Client, RelayLimits, RelayStatus};
use std::time::Duration;

/// 32 letters and digits, without those mistaken for another: I, L, O and U.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const LENGTH: usize = 8;
const PREFIX: &str = "ambra://join/";
const KIND: Kind = Kind::Custom(30078);
const IDENTIFIER: &str = "note";
const MAX_LINK: usize = 8192;

pub fn new_code() -> Result<String> {
    let mut bytes = [0; LENGTH];
    getrandom::fill(&mut bytes).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(bytes.iter().map(|byte| ALPHABET[usize::from(byte % 32)] as char).collect())
}

/// The link that opens Ambra on the join screen, with the code as it's meant to be read.
pub fn link(code: &str) -> String {
    let (start, end) = code.split_at(LENGTH / 2);
    format!("{PREFIX}{start}-{end}")
}

/// The code in a join link, however it was typed; none if this isn't one.
pub fn code(link: &str) -> Option<String> {
    let typed = link.trim();
    let typed = typed.get(..PREFIX.len()).filter(|start| start.eq_ignore_ascii_case(PREFIX)).map(|_| &typed[PREFIX.len()..])?;
    let code: String = typed.chars()
        .filter(|c| !matches!(c, '-' | '/') && !c.is_whitespace())
        .map(|c| match c.to_ascii_uppercase() { 'O' => '0', 'I' | 'L' => '1', c => c })
        .collect();
    (code.len() == LENGTH && code.bytes().all(|byte| ALPHABET.contains(&byte))).then_some(code)
}

async fn keys(code: &str) -> Result<Keys> {
    let code = code.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut secret = zeroize::Zeroizing::new([0; 32]);
        let cost = scrypt::Params::new(16, 8, 1, 32).map_err(|e| e.to_string())?;
        scrypt::scrypt(code.as_bytes(), b"ambra/invite/v1", &cost, secret.as_mut()).map_err(|e| e.to_string())?;
        Ok(Keys::new(SecretKey::from_slice(secret.as_ref())?))
    }).await?
}

async fn relay(url: &str) -> Result<Client> {
    // A program that also links aws-lc-rs has no default, and the relay client panics without one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut limits = RelayLimits::default();
    limits.messages.max_size = Some(32 * 1024);
    limits.events.max_size = Some(24 * 1024);
    let client = Client::builder().relay_limits(limits).connect_timeout(Duration::from_secs(6)).build();
    client.add_relay(url).await?;
    client.connect().and_wait(Duration::from_secs(6)).await;
    if client.relays().await.values().any(|relay| relay.status() == RelayStatus::Connected) { return Ok(client); }
    client.shutdown().await;
    Err("Couldn't reach the relay".into())
}

/// Leaves `link` where the code finds it, for `lasts`.
pub async fn publish(code: &str, link: &str, lasts: Duration) -> Result<()> {
    publish_to(&signaling::Signaling::defaults(), code, link, lasts).await
}

async fn publish_to(urls: &[String], code: &str, link: &str, lasts: Duration) -> Result<()> {
    let keys = keys(code).await?;
    let content = nip44::encrypt(keys.secret_key(), &keys.public_key(), link, nip44::Version::V2)?;
    let event = EventBuilder::new(KIND, content)
        .tags([Tag::identifier(IDENTIFIER), Tag::expiration(Timestamp::from_secs(signaling::now() + lasts.as_secs()))])
        .finalize(&keys)?;
    let (done, mut outcomes) = tokio::sync::mpsc::channel(urls.len().max(1));
    for url in urls.to_owned() {
        let (event, done) = (event.clone(), done.clone());
        // Each on its own: one relay is enough to go on, and the slower ones still get it after that.
        tokio::spawn(async move {
            let sent = async {
                let client = relay(&url).await?;
                let mut sent = false;
                for relay in client.relays().await.into_values() { sent |= relay.send_event(&event).ok_timeout(Duration::from_secs(4)).await.is_ok(); }
                client.shutdown().await;
                Result::Ok(sent)
            }.await;
            let _ = done.send(sent.unwrap_or(false)).await;
        });
    }
    drop(done);
    while let Some(sent) = outcomes.recv().await { if sent { return Ok(()); } }
    Err("No relay took the invite".into())
}

/// The pairing link a join link stands for.
pub async fn resolve(join: &str) -> Result<String> {
    resolve_from(&signaling::Signaling::defaults(), join).await
}

async fn resolve_from(urls: &[String], join: &str) -> Result<String> {
    let code = code(join).ok_or("That isn't an invite code. It has 8 letters and digits.")?;
    let keys = keys(&code).await?;
    // Whichever relay finds it first; the rest are dropped with this.
    let mut searches: futures_util::stream::FuturesUnordered<_> = urls.iter().map(|url| read(url, &keys)).collect();
    let mut reached = false;
    while let Some(found) = searches.next().await {
        match found {
            Ok(Some(link)) if link.starts_with("ambra://pair/") => return Ok(link),
            Ok(_) => reached = true,
            Err(_) => {}
        }
    }
    Err(if reached { "No invite has that code. Check it, or ask for a new one." }
        else { "Couldn't look up the invite. Check your internet connection and try again." }.into())
}

async fn read(url: &str, keys: &Keys) -> Result<Option<String>> {
    let client = relay(url).await?;
    let found = client
        .fetch_events(Filter::new().kind(KIND).author(keys.public_key()).identifier(IDENTIFIER).limit(1))
        .timeout(Duration::from_secs(6))
        .max_events(4)
        .await;
    client.shutdown().await;
    Ok(found?.iter()
        .filter(|event| event.content.len() <= 2 * MAX_LINK && event.verify().is_ok() && !event.is_expired())
        .find_map(|event| nip44::decrypt(keys.secret_key(), &event.pubkey, &event.content).ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_read_however_it_is_typed() {
        for typed in ["ambra://join/K7QM-2XPD", " AMBRA://join/k7qm 2xpd ", "ambra://join/K7QM2XPD/"] {
            assert_eq!(code(typed).as_deref(), Some("K7QM2XPD"), "{typed}");
        }
        assert_eq!(code("ambra://join/oil0-0000").as_deref(), Some("01100000"));
        for other in ["K7QM-2XPD", "ambra://pair/K7QM-2XPD", "ambra://join/K7QM-2XP", "ambra://join/K7QM-2XPU", "ambra://join/K7QM-2XPÉ", "é", ""] {
            assert_eq!(code(other), None, "{other}");
        }
        let made = new_code().unwrap();
        assert_eq!(code(&link(&made)), Some(made));
    }

    #[tokio::test]
    async fn a_code_finds_its_link_and_no_other_does() {
        let relay = nostr_sdk::prelude::LocalRelay::builder().build();
        relay.run().await.unwrap();
        let urls = ["ws://127.0.0.1:1".to_string(), relay.url().await.to_string()];
        let pairing = "ambra://pair/abc?invite=K7QM2XPD";
        publish_to(&urls, "K7QM2XPD", pairing, Duration::from_secs(60)).await.unwrap();
        assert_eq!(resolve_from(&urls, "ambra://join/k7qm-2xpd").await.unwrap(), pairing);
        assert!(resolve_from(&urls, "ambra://join/K7QM-2XPE").await.unwrap_err().to_string().contains("No invite"));
        relay.shutdown();
        assert!(resolve_from(&urls, "ambra://join/K7QM-2XPD").await.unwrap_err().to_string().contains("connection"));
    }

    /// Against the real relays: `cargo test -- --ignored real_relays`.
    #[tokio::test]
    #[ignore]
    async fn real_relays_keep_an_invite() {
        let code = new_code().unwrap();
        let started = std::time::Instant::now();
        keys(&code).await.unwrap();
        eprintln!("derived in {:?}", started.elapsed());
        let started = std::time::Instant::now();
        publish(&code, "ambra://pair/test", Duration::from_secs(120)).await.unwrap();
        eprintln!("published in {:?}", started.elapsed());
        let started = std::time::Instant::now();
        assert_eq!(resolve(&link(&code)).await.unwrap(), "ambra://pair/test");
        eprintln!("resolved in {:?}", started.elapsed());
    }
}
