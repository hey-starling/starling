//! Credential-free local message addresses. Do not normalize untrusted paths before validating them.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn message_id(url: &str) -> Option<&str> {
    let id = url.strip_prefix("starling://messages/")?;
    valid_id(id).then_some(id)
}
fn valid_id(id: &str) -> bool {
    id.len() == 26
        && matches!(id.as_bytes()[0], b'0'..=b'7')
        && id.bytes().all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b))
}
pub fn url(id: &str) -> Option<String> {
    valid_id(id).then(|| format!("starling://messages/{id}"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn message_links_accept_only_one_canonical_local_message_id() {
        let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
        assert_eq!(message_id(&url(id).unwrap()), Some(id));
        for raw in include_str!("../../tests/fixtures/message-links-invalid.txt").lines() {
            assert_eq!(message_id(raw), None, "{raw}");
        }
    }
}
