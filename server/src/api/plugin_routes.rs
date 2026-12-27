//! What a provider offers beyond the common routes. The server has already checked who is calling
//! (`access.rs`): `/api/local/…` reaches a plugin only from the server's computer or its admins.
use super::*;
use crate::live_pcm;
use axum::http::header::{ACCEPT, VARY};

/// The largest request body passed on; no provider route takes more than settings.
const BODY_LIMIT: usize = 1024 * 1024;

/// `/api/{id}/…` and `/api/connect/{id}…` go to the provider's `shared` routes, and
/// `/api/local/{id}/…` to its `local` ones, with the rest of the path as it came.
pub(super) fn destination(path: &str) -> Option<(ProviderId, String)> {
    let path = path.strip_prefix("/api/")?;
    // The access check read the path as it is. The HTTP client would resolve these, and turn a
    // shared path into a local one.
    let lower = path.to_ascii_lowercase();
    if path.split('/').any(|part| part == "." || part == "..") || lower.contains("%2e") || path.contains('\\') || lower.contains("%5c") {
        return None;
    }
    let (kind, named) = match path.split_once('/')? {
        ("local", rest) => ("local", rest),
        ("connect", rest) => return Some((rest.split('/').next()?.parse().ok()?, format!("shared/connect/{rest}"))),
        _ => ("shared", path),
    };
    Some((named.split('/').next()?.parse().ok()?, format!("{kind}/{named}")))
}

pub(super) async fn forward(
    State(state): State<AppState>, caller: Option<Extension<crate::access::Caller>>, request: Request,
) -> Result<Response, ApiError> {
    let unknown = || ApiError::not_found("There is nothing here".into());
    let (provider, mut path) = destination(request.uri().path()).ok_or_else(unknown)?;
    if !state.plugins.knows(provider) {
        return Err(unknown());
    }
    if let Some(query) = request.uri().query() {
        path = format!("{path}?{query}");
    }
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, BODY_LIMIT).await.map_err(|_| ApiError::bad_request("The request is too large"))?;
    let client = caller.and_then(|Extension(caller)| caller.client_id);
    let answer = state.plugins.client(provider).await?.forward(parts.method, &path, &parts.headers, client.as_deref(), body).await?;
    let mut response = Response::new(Body::empty());
    *response.status_mut() = answer.status();
    for name in [CONTENT_TYPE, CONTENT_LENGTH, CACHE_CONTROL] {
        copy_header(answer.headers(), response.headers_mut(), name);
    }
    // Streamed: event routes never end.
    *response.body_mut() = Body::from_stream(answer.bytes_stream());
    Ok(response)
}

/// Encoding takes most of a processor core, and saves nothing on the server's own computer.
fn wants_flac(peer: Option<std::net::SocketAddr>, headers: &HeaderMap) -> bool {
    let here = |ip: std::net::IpAddr| ip.is_loopback() || ambra_net::lan::local_addresses(0).iter().any(|own| own.ip() == ip);
    !peer.is_some_and(|peer| here(peer.ip().to_canonical()))
        && headers.get(ACCEPT).and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.split(',').any(|mime| mime.trim() == live_pcm::FLAC_MIME))
}

/// A stream the session reserved with a provider that renders live.
pub(super) async fn live(
    State(state): State<AppState>, Extension(caller): Extension<crate::access::Caller>, Path(stream_id): Path<String>,
    peer: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>, headers: HeaderMap,
) -> Result<Response, ApiError> {
    if headers.contains_key(RANGE) {
        return Ok((StatusCode::RANGE_NOT_SATISFIABLE, "Live PCM is not byte-seekable; seek through the shared session").into_response());
    }
    let compressed = wants_flac(peer.map(|Extension(axum::extract::ConnectInfo(peer))| peer), &headers);
    let live = state.plugins.live_stream(&stream_id).ok_or_else(|| ApiError::not_found("This live stream has ended".into()))?;
    let stream = live.open(&stream_id, caller.client_id.as_deref(), compressed).await?;
    Response::builder()
        .header(CONTENT_TYPE, if compressed { live_pcm::FLAC_MIME } else { live_pcm::MIME })
        .header(VARY, "Accept")
        .header(CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(Body::from_stream(stream.bytes_stream()))
        .map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::{ACCEPT, HeaderMap, destination, live_pcm, wants_flac};

    #[test]
    fn live_audio_is_compressed_only_for_apps_elsewhere_that_take_it() {
        let asks = HeaderMap::from_iter([(ACCEPT, format!("{}, {}", live_pcm::FLAC_MIME, live_pcm::MIME).parse().unwrap())]);
        assert!(wants_flac(Some("203.0.113.20:5000".parse().unwrap()), &asks));
        assert!(!wants_flac(Some("127.0.0.1:5000".parse().unwrap()), &asks));
        assert!(!wants_flac(Some("[::ffff:127.0.0.1]:5000".parse().unwrap()), &asks));
        // The app reaches its own server at any of this computer's addresses.
        assert!(ambra_net::lan::local_addresses(5000).into_iter().all(|own| !wants_flac(Some(own), &asks)));
        assert!(!wants_flac(Some("203.0.113.20:5000".parse().unwrap()), &HeaderMap::new()));
    }

    #[test]
    fn provider_routes_keep_their_paths_and_their_side_of_the_access_check() {
        let to = |path: &str| destination(path).map(|(provider, path)| (provider.to_string(), path));
        let some = |provider: &str, path: &str| Some((provider.to_owned(), path.to_owned()));
        assert_eq!(to("/api/spotify/playback/status"), some("spotify", "shared/spotify/playback/status"));
        assert_eq!(to("/api/connect/spotify/events"), some("spotify", "shared/connect/spotify/events"));
        assert_eq!(to("/api/connect/spotify"), some("spotify", "shared/connect/spotify"));
        assert_eq!(to("/api/local/spotify/playback"), some("spotify", "local/spotify/playback"));
        assert_eq!(to("/api/local"), None);
        for escape in ["/api/spotify/../../local/spotify/playback", "/api/spotify/%2E%2e/x", "/api/spotify/.%2e/x", "/api/spotify/..\\local", "/api/./local/x"] {
            assert_eq!(to(escape), None, "{escape}");
        }
        assert_eq!(to("/elsewhere/spotify"), None);
    }
}
