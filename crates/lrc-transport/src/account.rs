//! Mutual challenge/response using a fresh directory secret for one target and controller.
use hmac::{Hmac, Mac};
use lrc_proto::{ClientHello, Message, ServerHello, SessionRoute};
use sha2::Sha256;

pub enum Role {
    Host,
    Controller,
}

/// Bind both nonces, the session ID, protocol version and initial geometry to the proof.
fn transcript(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(match role {
        Role::Host => b"LRC/session/v1/host",
        Role::Controller => b"LRC/session/v1/controller",
    });
    mac.update(&Message::SessionHello(client, route).encode());
    mac.update(&Message::ServerHello(server).encode());
    mac
}

pub fn proof(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
) -> [u8; 32] {
    transcript(secret, role, client, server, route)
        .finalize()
        .into_bytes()
        .into()
}

pub fn verify(
    secret: &str,
    role: Role,
    client: ClientHello,
    server: ServerHello,
    route: SessionRoute,
    got: &[u8; 32],
) -> bool {
    transcript(secret, role, client, server, route)
        .verify_slice(got)
        .is_ok()
}

pub fn parse_id(text: &str) -> Option<[u8; 16]> {
    if text.len() != 32 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut id = [0; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(id)
}

pub fn valid_secret(secret: &str) -> bool {
    secret.len() == 64 && secret.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_is_bound_to_role_session_and_handshake() {
        let mut client = ClientHello {
            version: 1,
            client_id: [3; 16],
            nonce_c: [4; 16],
        };
        let server = ServerHello {
            version: 1,
            width: 800,
            height: 600,
            rotation: 0,
            nonce_s: [5; 16],
        };
        let tag = proof("first", Role::Host, client, server, SessionRoute::Tcp);
        assert!(verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "second",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "first",
            Role::Controller,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
        assert!(!verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tunnel,
            &tag
        ));
        client.client_id[0] ^= 1;
        assert!(!verify(
            "first",
            Role::Host,
            client,
            server,
            SessionRoute::Tcp,
            &tag
        ));
    }
}
