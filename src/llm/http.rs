//! The HTTP clients providers talk through: timeouts by where the endpoint runs,
//! and the clients for chat and OAuth requests.

use std::cell::Cell;
use std::time::Duration;

/// How long to wait for a TCP connection before giving up. Reaching the peer
/// is fast or it is not happening, wherever the peer lives, so both
/// localities share this.
pub(super) const CHAT_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// How often idle connections are keepalive-probed, so a dead peer is noticed
/// rather than held open.
pub(super) const CHAT_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// How long a *cloud* chat client tolerates a completely silent socket
/// mid-response. A live SSE stream never goes minutes without a frame (even
/// keep-alive comments count as reads), so five minutes of silence from a
/// hosted API means the connection is dead, not busy.
pub(super) const CLOUD_READ_TIMEOUT: Duration = Duration::from_secs(300);

/// Where the endpoint a chat client talks to actually runs. The two
/// localities differ on exactly one thing: what a silent socket means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Locality {
    /// A hosted API across the network. Silence is a stall, and the read
    /// timeout is what turns a hung connection into a transient error the
    /// agent's backoff-retry loop can act on.
    Cloud,
    /// An inference server on this machine (llama.cpp and friends). Silence
    /// is *normal* here: a large GGUF on weak hardware can prefill a long
    /// prompt for many minutes before it emits its first token, and there is
    /// no network in between to go wrong. A read timeout does not detect a
    /// dead peer in that setting, it kills a working one, so the local
    /// policy keeps only the connect timeout, which still fails fast when the
    /// server is not up at all.
    Local,
}

thread_local! {
    /// Locality the next chat client built on this thread is given. Cloud is
    /// the default because every hosted provider builds its client eagerly at
    /// construction; [`with_local_inference_timeouts`] flips it for the
    /// duration of one constructor.
    static CLIENT_LOCALITY: Cell<Locality> = const { Cell::new(Locality::Cloud) };
}

/// Build the chat client(s) `build` constructs under the local-inference
/// timeout policy instead of the cloud one.
///
/// The provider adapters build their `reqwest::Client` inside their own
/// constructors and expose no seam to inject one, so the locality is
/// announced *around* the construction rather than passed into it. `build`
/// runs to completion synchronously on this thread, so the scope covers
/// exactly the clients it creates, and the previous locality is restored even
/// if `build` panics.
///
/// The only caller is the llama.cpp plugin, so a build without it has nothing
/// to flip the locality for — dead code, not a mistake. The tests below still
/// exercise the scope itself either way.
#[cfg_attr(not(feature = "provider-llamacpp"), allow(dead_code))]
pub(crate) fn with_local_inference_timeouts<T>(build: impl FnOnce() -> T) -> T {
    struct Restore(Locality);
    impl Drop for Restore {
        fn drop(&mut self) {
            CLIENT_LOCALITY.set(self.0);
        }
    }
    let _restore = Restore(CLIENT_LOCALITY.get());
    CLIENT_LOCALITY.set(Locality::Local);
    build()
}

/// The read timeout the next chat client built on this thread will carry;
/// `None` when silence is not treated as failure (see [`Locality::Local`]).
pub(crate) fn client_read_timeout() -> Option<Duration> {
    match CLIENT_LOCALITY.get() {
        Locality::Cloud => Some(CLOUD_READ_TIMEOUT),
        Locality::Local => None,
    }
}

/// Where the endpoint at `base_url` runs, judged from the address alone.
///
/// The provider *kind* is not enough to answer this. llama.cpp is not the
/// only inference server that runs on the user's own machine: LM Studio,
/// vLLM and text-generation-webui all speak the OpenAI wire shape, so they
/// are configured as an `openai` provider pointed at
/// `http://127.0.0.1:1234/v1` and would otherwise inherit the cloud read
/// timeout that [`Locality::Local`] exists to remove.
///
/// What decides it is loopback, and only loopback. Anything further than
/// this machine has a network in it that can go quiet, which is the thing the
/// detector is for; an inference server Wizard started somewhere else is
/// covered by [`with_local_inference_timeouts`] instead of by its address.
pub(crate) fn endpoint_locality(base_url: &str) -> Locality {
    match url_host(base_url) {
        Some(host) if host_is_loopback(&host) => Locality::Local,
        _ => Locality::Cloud,
    }
}

/// Host of `base_url`, lowercased, with the scheme, userinfo, port and path
/// stripped (and IPv6 brackets removed). `None` when the string carries
/// nothing host-shaped, which is treated as [`Locality::Cloud`]: the
/// policy that fails safe.
pub(super) fn url_host(base_url: &str) -> Option<String> {
    let rest = base_url
        .split_once("://")
        .map_or(base_url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(inner) = authority.strip_prefix('[') {
        // `[::1]:8080`: the brackets exist precisely because a bare IPv6
        // literal cannot be split on the port colon.
        inner.split_once(']').map(|(host, _)| host)?
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether `host` (already lowercased) names this machine's own loopback.
///
/// A private range used to count, and that is the bug: `10.0.0.5` is as often
/// a reverse proxy, a gateway or a corporate egress in front of a hosted API
/// as it is somebody's llama-server, and a proxy is exactly where a silent
/// hang happens. One benchmark trial sat 604 s on one with no detector to cut
/// it. `.local`, `.lan` and single-label names went the same way, for the same
/// reason.
///
/// A model server on another box on the LAN now gets the 300 s detector. That
/// costs it nothing unless it goes five minutes without a byte, and if Wizard
/// started it, [`with_local_inference_timeouts`] exempts it wherever it runs.
pub(super) fn host_is_loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        // `0.0.0.0` is how a good many people write down the address of a
        // server they started on this machine.
        return ip.is_loopback() || ip.is_unspecified();
    }
    if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        return ip.is_loopback() || ip.is_unspecified();
    }
    false
}

/// The read timeout a chat client for `base_url` should carry.
///
/// `None` (no stall detector) when *either* signal says the endpoint is
/// local: the address itself, or the [`with_local_inference_timeouts`] scope
/// the client is being built in. Neither subsumes the other: a hosted
/// provider kind can be pointed at loopback, and a llama-server can be
/// reached over a public name (an SSH tunnel, a Tailscale hostname), so a
/// client is given the cloud policy only when both say cloud.
pub(crate) fn client_read_timeout_for(base_url: &str) -> Option<Duration> {
    match endpoint_locality(base_url) {
        Locality::Local => None,
        Locality::Cloud => client_read_timeout(),
    }
}

/// HTTP client builder for the chat backends. A generation can legitimately
/// stream for many minutes, so there is never an overall request timeout;
/// instead the client fails fast when it can't connect and keepalive-probes
/// idle connections. Whether it *also* errors out of a silent stream is the
/// caller's `read_timeout`, which comes from [`client_read_timeout_for`];
/// see [`Locality`]. Every chat backend builds through here, Ollama included:
/// "the local one" points at another machine often enough that it needs the
/// same stall detector, and `client_read_timeout_for` is what keeps a genuinely
/// local host exempt.
pub(crate) fn chat_http_builder(read_timeout: Option<Duration>) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder()
        .connect_timeout(CHAT_CONNECT_TIMEOUT)
        .tcp_keepalive(CHAT_TCP_KEEPALIVE);
    match read_timeout {
        Some(read_timeout) => builder.read_timeout(read_timeout),
        None => builder,
    }
}

/// Whole-request ceiling for an OAuth token endpoint call.
///
/// A token exchange or refresh is a small form POST answered in well under a
/// second; nothing about it streams, so unlike a chat completion it *can* be
/// given a total timeout, and it has to be. The refresh happens on the way
/// into a model call, under the token source's mutex, so a token endpoint that
/// accepts the connection and then never answers — a black-holed route, a
/// half-open NAT binding, a load balancer holding the socket — parks the turn
/// forever with no error to classify and no retry to make. That is
/// indistinguishable from the agent having decided to stop.
pub(super) const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// HTTP client builder for an OAuth token endpoint, with `timeout` as the
/// whole-request ceiling. Separate from [`oauth_http_client`] only so a test
/// can build the same policy with a ceiling it can wait for; production has
/// exactly one caller and exactly one number.
pub(crate) fn oauth_http_builder(timeout: Duration) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(CHAT_CONNECT_TIMEOUT)
        .timeout(timeout)
}

/// The HTTP client every OAuth token-endpoint call goes through.
///
/// Built per call site rather than shared, because these are rare (a sign-in,
/// a refresh every hour or so) and a client is cheap next to the TLS handshake
/// it is about to do. What matters is that none of them is a bare
/// `reqwest::Client::new()`: that client has **no** connect timeout and **no**
/// request timeout, which is the one configuration under which a refresh can
/// hang for the lifetime of the process.
pub(crate) fn oauth_http_client() -> reqwest::Client {
    oauth_http_builder(OAUTH_REQUEST_TIMEOUT)
        .build()
        // Builder construction only fails when the TLS backend cannot
        // initialize; a default client is worse but still works, and a panic
        // here would take down a sign-in that might otherwise have succeeded.
        .unwrap_or_default()
}
