//! Friends: people let in for a while, to listen along on their own devices.
//!
//! An invite link lets one device in without approving a code. That device gets a token like a
//! paired one, but only the few requests listed here: it follows one session, adds to its queue,
//! and plays it on its own outputs. It never sees the owner's outputs, library or history, and
//! only streams the songs that session is playing, while it plays them.
//!
//! Friends are kept apart from paired devices in the settings, so a server too old to know them
//! lets them do nothing rather than everything.

use axum::{
    Json, Router,
    extract::State,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    network::{Network, SharedNetwork, error, now_ms},
    server_config::{PairedClient, random_hex, token_hash},
    session::Sessions,
};
use std::sync::Arc;

/// How long an unused invite link works.
const INVITE_LASTS_MS: u64 = 24 * 3_600_000;
const MAX_INVITES: usize = 32;
const MAX_HOURS: u64 = 24 * 365;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Friend {
    #[serde(flatten)]
    pub client: PairedClient,
    /// When they are let out again; never, if none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// The session they listen to.
    pub session: String,
    /// They let the owner start music on their device without asking each time.
    #[serde(default)]
    pub always: bool,
    /// The invite they came in with, so the same device can finish pairing if its first try was cut off.
    invite_sha256: String,
}

impl Friend {
    pub fn welcome(&self) -> bool {
        self.expires_at_ms.is_none_or(|at| now_ms() < at)
    }

    #[cfg(test)]
    pub fn for_tests(id: &str, name: &str) -> Self {
        let client = PairedClient { id: id.into(), name: name.into(), token_sha256: token_hash(id), paired_at_ms: 0, public_key: None };
        Self { client, expires_at_ms: None, session: "main".into(), always: false, invite_sha256: String::new() }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Invite {
    id: String,
    /// Who it's for: what their device is called here.
    name: String,
    secret_sha256: String,
    /// How long they may stay once in; until removed, if none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hours: Option<u64>,
    session: String,
    expires_at_ms: u64,
}

impl Invite {
    pub fn open(&self) -> bool {
        now_ms() < self.expires_at_ms
    }
}

/// What a friend's device may ask for. Everything not listed is refused, so a route added later
/// is closed to friends until it is added here.
pub fn may(method: &Method, path: &str, client_id: &str) -> bool {
    let read = matches!(*method, Method::GET | Method::HEAD);
    if let Some(rest) = path.strip_prefix("/api/endpoints/") {
        // Its own reports and commands (`endpoints.rs` checks the device again).
        return rest.split_once('/').is_some_and(|(id, action)| id == client_id && !action.contains('/'));
    }
    if media(path).is_some() { return read; }
    if let Some(rest) = path.strip_prefix("/api/providers/") {
        let parts: Vec<&str> = rest.split('/').collect();
        return read && matches!(parts.as_slice(),
            [_, "icon"] | [_, "albums", _, "tracks"] | [_, "artists", _] | [_, "artists", _, "albums" | "metadata" | "biography"]
            | [_, "tracks", _, "metadata" | "playback"]);
    }
    if read {
        return matches!(path, "/api/network/session" | "/api/providers" | "/api/auth/status" | "/api/session" | "/api/session/stream"
            | "/api/session/clock" | "/api/sessions" | "/api/endpoints" | "/api/lyrics" | "/api/search/tracks" | "/api/search/providers"
            | "/api/search/catalog" | "/api/artwork/thumbnail" | "/api/artwork/palette");
    }
    *method == Method::POST && matches!(path, "/api/session/command" | "/api/session/queue" | "/api/credits/track" | "/api/credits/album" | "/api/quality/artwork")
}

/// The song a request streams, as the part of its path that names it; none for any other request.
pub fn media(path: &str) -> Option<String> {
    let decoded = |path: &str| urlencoding::decode(path).map_or_else(|_| path.to_owned(), |path| path.into_owned());
    if let Some(rest) = path.strip_prefix("/api/providers/") {
        let parts: Vec<&str> = rest.split('/').collect();
        return match parts.as_slice() {
            [provider, "tracks", id, "stream" | "manifest.mpd" | "playlist.m3u8"] | [provider, "tracks", id, "dash", _] => Some(decoded(&format!("/api/providers/{provider}/tracks/{id}"))),
            _ => None,
        };
    }
    let file = path.strip_prefix("/api/music/local/files/").or_else(|| path.strip_prefix("/api/playback/live/"))?;
    (!file.contains('/')).then(|| decoded(path))
}

impl Network {
    /// The friend whose token this is, while they are welcome.
    pub fn friend_for_token(&self, token: &str, peer_key: Option<ambra_net::PublicKey>) -> Option<Friend> {
        let hash = token_hash(token);
        self.config.read().ok()?.friends.iter()
            .find(|friend| friend.welcome() && crate::server_config::constant_time_eq(friend.client.token_sha256.as_bytes(), hash.as_bytes()))
            .filter(|friend| friend.client.public_key.is_none_or(|key| Some(key) == peer_key))
            .cloned()
    }

    pub fn friend(&self, id: &str) -> Option<Friend> {
        self.config.read().ok()?.friends.iter().find(|friend| friend.client.id == id).cloned()
    }

    pub fn server_name(&self) -> String {
        self.config.read().map(|config| config.name.clone()).unwrap_or_default()
    }

    /// Whether the owner may start music on a friend's device without asking.
    pub fn set_always(&self, id: &str, always: bool) -> Result<(), String> {
        self.update(|config| {
            for friend in config.friends.iter_mut().filter(|friend| friend.client.id == id) { friend.always = always; }
            Ok(())
        }).map(|_| ())
    }

    /// Lets a device in with an invite's secret, and uses the invite up.
    pub fn accept_invite(&self, secret: &str, client_id: &str, key: Option<ambra_net::PublicKey>) -> Result<(String, Friend), Response> {
        let hash = token_hash(secret);
        let token = {
            use base64::Engine;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(crate::server_config::random_bytes::<32>())
        };
        let mut joined = None;
        self.update(|config| {
            // The ID names the device's output, and nobody approves it: it can't take another's.
            if config.paired_clients.iter().any(|client| client.id == client_id) {
                return Err("This device already has full access to this server".into());
            }
            let before = config.friends.iter().find(|friend| friend.client.id == client_id).cloned();
            if before.as_ref().is_some_and(|friend| friend.client.public_key != key) {
                return Err("Another device already uses this one's ID".into());
            }
            let client = |name: String| PairedClient { id: client_id.to_owned(), name, token_sha256: token_hash(&token), paired_at_ms: now_ms(), public_key: key };
            let friend = if let Some(index) = config.friend_invites.iter().position(|invite| invite.open() && invite.secret_sha256 == hash) {
                let invite = config.friend_invites.remove(index);
                Friend {
                    client: client(invite.name),
                    expires_at_ms: invite.hours.map(|hours| now_ms() + hours * 3_600_000),
                    session: invite.session,
                    always: false,
                    invite_sha256: hash.clone(),
                }
            } else if let Some(friend) = before.filter(|friend| friend.welcome() && friend.invite_sha256 == hash) {
                Friend { client: client(friend.client.name.clone()), ..friend }
            } else {
                return Err("This invite has been used or has run out. Ask for a new one.".into());
            };
            config.friends.retain(|other| other.client.id != client_id);
            config.friends.push(friend.clone());
            joined = Some(friend);
            Ok(())
        }).map_err(|message| error(StatusCode::FORBIDDEN, message))?;
        joined.map(|friend| (token, friend)).ok_or_else(|| error(StatusCode::INTERNAL_SERVER_ERROR, "The invite could not be used"))
    }

    fn remove_friend(&self, id: &str) -> Result<bool, String> {
        let mut removed = false;
        self.update(|config| {
            let before = config.friends.len() + config.friend_invites.len();
            config.friends.retain(|friend| friend.client.id != id);
            config.friend_invites.retain(|invite| invite.id != id && invite.open());
            removed = config.friends.len() + config.friend_invites.len() < before;
            Ok(())
        })?;
        Ok(removed)
    }
}

#[derive(Clone)]
struct Owner { network: SharedNetwork, sessions: Arc<Sessions> }

/// The owner's side, under the administration prefix (`access::LOCAL_ONLY_PREFIX`).
pub fn router<S: Clone + Send + Sync + 'static>(network: SharedNetwork, sessions: Arc<Sessions>) -> Router<S> {
    Router::new()
        .route("/api/local/friends", get(list))
        .route("/api/local/friends/invite", post(invite))
        .route("/api/local/friends/remove", post(remove))
        .with_state(Owner { network, sessions })
}

async fn list(State(owner): State<Owner>) -> Response {
    let Ok(config) = owner.network.config.read().map(|config| config.clone()) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Server settings are unavailable");
    };
    let listening = owner.sessions.playing_devices();
    Json(json!({
        "friends": config.friends.iter().filter(|friend| friend.welcome()).map(|friend| json!({
            "id": friend.client.id, "name": friend.client.name, "expiresAtMs": friend.expires_at_ms,
            "listening": listening.contains(&friend.client.id),
        })).collect::<Vec<_>>(),
        "invites": config.friend_invites.iter().filter(|invite| invite.open()).map(|invite| json!({
            "id": invite.id, "name": invite.name, "hours": invite.hours, "expiresAtMs": invite.expires_at_ms,
        })).collect::<Vec<_>>(),
    })).into_response()
}

#[derive(Deserialize)]
struct InviteBody {
    name: String,
    hours: Option<u64>,
    session: Option<String>,
}

async fn invite(State(owner): State<Owner>, Json(body): Json<InviteBody>) -> Response {
    let name = body.name.trim().to_owned();
    if name.is_empty() || name.chars().count() > 40 || name.chars().any(char::is_control) {
        return error(StatusCode::BAD_REQUEST, "A friend's name is 1 to 40 characters");
    }
    if body.hours.is_some_and(|hours| !(1..=MAX_HOURS).contains(&hours)) {
        return error(StatusCode::BAD_REQUEST, "Choose between an hour and a year");
    }
    let secret = random_hex(16);
    let invite = Invite {
        id: random_hex(8), name, secret_sha256: token_hash(&secret), hours: body.hours,
        session: body.session.unwrap_or_else(|| crate::session::MAIN_SESSION.into()), expires_at_ms: now_ms() + INVITE_LASTS_MS,
    };
    // Apps take the secret off the link before reading the rest, so it's an ordinary pairing link to them.
    let (link, svg) = match crate::network::pairing_link(&owner.network, Some(&secret)) { Ok(link) => link, Err(response) => return response };
    let id = invite.id.clone();
    let saved = owner.network.update(|config| {
        config.friend_invites.retain(Invite::open);
        if config.friend_invites.len() >= MAX_INVITES { return Err("Remove an unused invite first".into()); }
        config.friend_invites.push(invite);
        Ok(())
    });
    match saved {
        Ok(_) => Json(json!({ "id": id, "payload": link, "svg": svg })).into_response(),
        Err(message) => error(StatusCode::BAD_REQUEST, message),
    }
}

#[derive(Deserialize)]
struct RemoveBody { id: String }

async fn remove(State(owner): State<Owner>, Json(body): Json<RemoveBody>) -> Response {
    // Stopped first: once removed, their device can't be told anything.
    if owner.network.friend(&body.id).is_some() { owner.sessions.dismiss(&body.id).await; }
    match owner.network.remove_friend(&body.id) {
        Ok(true) => Json(json!({})).into_response(),
        Ok(false) => error(StatusCode::NOT_FOUND, "They no longer have access"),
        Err(message) => error(StatusCode::INTERNAL_SERVER_ERROR, message),
    }
}

/// Lets friends out when their time is up, and stops the music on their devices.
pub async fn see_out(network: SharedNetwork, sessions: Arc<Sessions>) {
    loop {
        let gone: Vec<String> = network.config.read()
            .map(|config| config.friends.iter().filter(|friend| !friend.welcome()).map(|friend| friend.client.id.clone()).collect())
            .unwrap_or_default();
        for id in gone {
            sessions.dismiss(&id).await;
            if let Err(message) = network.remove_friend(&id) { eprintln!("Could not remove a friend's access: {message}"); }
        }
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friends_may_only_do_what_is_listed() {
        let get = |path: &str| may(&Method::GET, path, "sam");
        let post = |path: &str| may(&Method::POST, path, "sam");
        for path in ["/api/session", "/api/session/stream", "/api/search/catalog", "/api/providers/tidal/albums/1/tracks",
            "/api/providers/tidal/tracks/1/stream", "/api/providers/tidal/tracks/1/dash/4", "/api/endpoints/sam/commands", "/api/lyrics"] {
            assert!(get(path), "{path}");
        }
        for path in ["/api/session/command", "/api/session/queue", "/api/endpoints/sam/presence"] { assert!(post(path), "{path}"); }
        for path in ["/api/state", "/api/library", "/api/local/friends", "/api/local/config", "/api/downloads", "/api/recommendations/mixes",
            "/api/music/local/tracks", "/api/providers/tidal/playlists", "/api/endpoints/desk/commands", "/api/endpoints/sam/x/y",
            "/api/providers/tidal/anything", "/api/plugins/x"] {
            assert!(!get(path), "{path}");
        }
        for path in ["/api/state", "/api/sessions", "/api/sessions/main/stages", "/api/local/friends/invite", "/api/auth/tidal/start",
            "/api/library/tracks", "/api/endpoints/desk/command", "/api/providers/tidal/tracks/1/stream"] {
            assert!(!post(path), "{path}");
        }
    }

    #[test]
    fn a_streams_path_names_its_song() {
        assert_eq!(media("/api/providers/tidal/tracks/1/dash/init").as_deref(), Some("/api/providers/tidal/tracks/1"));
        assert_eq!(media("/api/providers/q/tracks/a%3Ab/stream").as_deref(), Some("/api/providers/q/tracks/a:b"));
        assert_eq!(media("/api/providers/tidal/tracks/1/metadata"), None);
        assert!(media("/api/playback/live/x").is_some());
        assert_eq!(media("/api/music/local/files/x/palette"), None);
    }

    #[test]
    fn an_invite_lets_one_device_in_until_its_time_is_up() {
        let directory = tempfile::tempdir().unwrap();
        let network = Network::for_tests(directory.path().join("server.json"));
        let key = ambra_net::Identity::generate().unwrap().public_key();
        let other = ambra_net::Identity::generate().unwrap().public_key();
        network.config.write().unwrap().paired_clients.push(PairedClient { id: "desk".into(), name: "Desk".into(), token_sha256: String::new(), paired_at_ms: 0, public_key: None });
        let offer = |secret: &str, hours| network.config.write().unwrap().friend_invites.push(Invite {
            id: "i".into(), name: "Sam".into(), secret_sha256: token_hash(secret), hours, session: "main".into(), expires_at_ms: now_ms() + 1000,
        });
        assert!(!network.admit_remote()(&key));
        offer("one", Some(1));
        assert!(network.admit_remote()(&key), "the link works from outside the network");
        assert!(network.accept_invite("wrong", "sam", Some(key)).is_err());
        assert!(network.accept_invite("one", "desk", Some(key)).is_err(), "never as one of the owner's own devices");
        let (token, friend) = network.accept_invite("one", "sam", Some(key)).unwrap();
        assert_eq!(friend.client.name, "Sam");
        assert!(network.friend_for_token(&token, Some(key)).is_some());
        assert!(network.friend_for_token(&token, Some(other)).is_none());
        assert!(network.paired_client_id(&token, Some(key)).is_none(), "a friend is never a paired device");
        assert!(network.accept_invite("one", "eve", Some(other)).is_err(), "an invite works once");
        let (again, _) = network.accept_invite("one", "sam", Some(key)).unwrap();
        assert!(network.friend_for_token(&token, Some(key)).is_none() && network.friend_for_token(&again, Some(key)).is_some());
        offer("two", None);
        assert!(network.accept_invite("two", "sam", Some(other)).is_err(), "another device can't take a friend's place");
        network.config.write().unwrap().friends[0].expires_at_ms = Some(now_ms() - 1);
        assert!(network.friend_for_token(&again, Some(key)).is_none(), "time is up");
        assert!(!network.is_paired_key(&key));
    }
}
