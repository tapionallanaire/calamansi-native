// SPDX-License-Identifier: GPL-3.0-or-later
//! Network code that knows nothing of the kernel: multiplayer rooms, the web service of the room list,
//! and the Artic Base client that reads a game from a real console.
#![allow(unused_variables, dead_code)] // Stubs. The integrator removes this with the last todo!.

pub mod artic;
pub mod room;
pub mod room_member;
pub mod web;

/// Settings of a `ureq` agent to start from. `ureq` alone panics at the first `https` address, because no crypto provider
/// is built into it: its default one, aws-lc, would come on top of `ring`, and rustls refuses to choose.
pub fn http_config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    // Deprecated for having no post-quantum key exchange, which the servers here do not need; aws-lc needs a C build.
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let tls = ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(provider).build();
    ureq::Agent::config_builder().tls_config(tls)
}

/// For plain requests: the room list, login, the update server.
pub fn http_agent() -> ureq::Agent {
    http_config().build().new_agent()
}

#[cfg(test)]
mod tests {
    #[test]
    fn https_has_a_crypto_provider() {
        // A server that hangs up: the request reaches the handshake and fails there, without a panic.
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let hangs_up = std::thread::spawn(move || drop(server.accept().unwrap()));
        assert!(super::http_agent().get(format!("https://{address}/")).call().is_err());
        hangs_up.join().unwrap();
    }
}
