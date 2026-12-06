//! Display brand name (`BRAND`) and backward-compatible historical brand names (`PAST_BRANDS`).
//!
//! When renaming the product again:
//! 1. Move the previous literal from `brand!()` into [`PAST_BRANDS`] (and `brand_slug!()` into [`PAST_BRAND_SLUGS`]).
//! 2. Update `brand!()` and `brand_slug!()` here (and mirror the constant in standalone scripts:
//!    `src/daemon/gui/i18n.js`, `src/hosts/claude-plugin/register.ts`, `desktop/macos/Peerly.swift`,
//!    and `src/daemon/approval-panel.js`).
//!
//! Protocol, wire, cryptographic, and binary identifiers that stay `reason-network` / `Reason Network` for
//! compatibility carry `TODO(brand)` comments at their definitions.

/// Compile-time product brand literal for `concat!` in `const` strings and CLI metadata.
#[macro_export]
macro_rules! brand {
    () => {
        "Starling"
    };
}

/// Compile-time lowercase brand slug for `concat!` in directories, git branches, and tags.
#[macro_export]
macro_rules! brand_slug {
    () => {
        "starling"
    };
}

/// Current user- and agent-facing product brand name.
pub const BRAND: &str = crate::brand!();

/// Current lowercase brand slug (used for worktree dirs, git branch prefixes, and session tags).
pub const BRAND_SLUG: &str = crate::brand_slug!();

/// Previous brand names still recognized in local transcripts, prompt-hook loop guards, address files, and skills.
pub const PAST_BRANDS: &[&str] = &["Peerly", "Reason Network"];

/// Previous lowercase brand slugs still recognized when pruning legacy worktrees and branches.
pub const PAST_BRAND_SLUGS: &[&str] = &["peerly"];

/// Current and past lowercase brand slugs, current first.
pub fn all_slugs() -> impl Iterator<Item = &'static str> {
    std::iter::once(BRAND_SLUG).chain(PAST_BRAND_SLUGS.iter().copied())
}

/// Replaces `{BRAND}` placeholders in static templates (such as `skill.md`).
pub fn apply(template: &str) -> String {
    template.replace("{BRAND}", BRAND)
}

/// Current and past brand names, current first.
pub fn all() -> impl Iterator<Item = &'static str> {
    std::iter::once(BRAND).chain(PAST_BRANDS.iter().copied())
}

/// Lowercase ASCII letters and digits of a brand name (spaces stripped), for `render::unheaded` header-spoof defense.
pub fn compact_lower(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).map(|c| c.to_ascii_lowercase()).collect()
}

/// Strips `"{brand} 来信："` for the current or any past brand.
pub fn strip_mail_head(s: &str) -> Option<&str> {
    for b in all() {
        if let Some(rest) = s.strip_prefix(b).and_then(|r| r.strip_prefix(" 来信：")) {
            return Some(rest);
        }
    }
    None
}

/// Strips `"📨 **{brand} 来信** · "` for the current or any past brand.
pub fn strip_bubble_head(s: &str) -> Option<&str> {
    let s = s.strip_prefix("📨 **")?;
    for b in all() {
        if let Some(rest) = s.strip_prefix(b).and_then(|r| r.strip_prefix(" 来信** · ")) {
            return Some(rest);
        }
    }
    None
}

/// Finds the byte slice after the first `"{brand} 来信："` occurrence in `s` (current or past brand).
pub fn after_mail_head(s: &str) -> Option<&str> {
    all()
        .filter_map(|b| {
            let head = format!("{b} 来信：");
            s.find(&head).map(|idx| (idx, idx + head.len()))
        })
        .min_by_key(|(idx, _)| *idx)
        .map(|(_, after)| &s[after..])
}

/// Whether `text` contains any current or past mail or bubble header (`MAIL_HEAD` / `BUBBLE_HEAD`).
pub fn contains_mail_or_bubble_head(text: &str) -> bool {
    all().any(|b| text.contains(&format!("{b} 来信：")) || text.contains(&format!("📨 **{b} 来信** · ")))
}

/// Whether `prompt` starts with any current or past reception marker (`"{brand} started/resumed this session"`) or
/// carries a reception letter with `"{brand} 自动接待"`.
pub fn is_reception_first(prompt: &str) -> bool {
    let prompt = prompt.trim_start();
    if all().any(|b| {
        prompt.starts_with(&format!("{b} started this session"))
            || prompt.starts_with(&format!("{b} resumed this session"))
    }) {
        return true;
    }
    let letter = crate::render::past_hidden_ids(prompt);
    strip_bubble_head(letter).is_some() && all().any(|b| letter.contains(&format!("{b} 自动接待")))
}

/// Whether `prompt` carries any current or past injected-mail, owed-reply, or retry marker, so `hook::typed` never
/// mistakes an injected frame for a user-typed `@` send.
pub fn is_injected_prompt(prompt: &str) -> bool {
    if contains_mail_or_bubble_head(prompt) {
        return true;
    }
    let trimmed = prompt.trim_start();
    all().any(|b| {
        trimmed.starts_with(&format!("{b} message"))
            || trimmed.starts_with(&format!("{b} 待回复："))
            || trimmed.starts_with(&format!("{b} 重试："))
    })
}

/// Marks quoted mail and bubble headers from any current or past brand as relayed (`（转述）`) in `history::query`.
pub fn mark_relayed_headers(mut text: String) -> String {
    for b in all() {
        text = text
            .replace(&format!("{b} 来信："), &format!("{b} 来信（转述）："))
            .replace(&format!("📨 **{b} 来信** · "), &format!("📨 **{b} 来信（转述）** · "));
    }
    text
}

/// Whether an address file begins with `"{brand} 地址 "` (current or past brand).
pub fn has_address_mark(path: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if !meta.is_file() {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let mut buf = [0u8; 64];
    let Ok(n) = f.read(&mut buf) else { return false };
    let head = &buf[..n];
    all().any(|b| head.starts_with(format!("{b} 地址 ").as_bytes()))
}

/// Whether `s` begins with `"{brand}："` (current or past brand), as in `@` direct-send hook receipts.
pub fn is_receipt_prefix(s: &str) -> bool {
    all().any(|b| s.starts_with(&format!("{b}：")))
}

/// Whether a `SKILL.md` file was written by us (current rendered skill or any past brand's skill header).
pub fn is_our_skill(content: &str) -> bool {
    content == crate::skill()
        || ((content.starts_with("---\nname: starling\n") || content.starts_with("---\nname: reason-network\n"))
            && all().any(|b| content.contains(&format!("# {b}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_and_past_brands_cover_headers_receptions_hooks_address_files_and_skills() {
        assert_eq!(BRAND, "Starling");
        assert!(PAST_BRANDS.contains(&"Peerly"));
        assert!(PAST_BRANDS.contains(&"Reason Network"));
        assert_eq!(apply("Welcome to {BRAND}!"), "Welcome to Starling!");

        for brand in ["Starling", "Peerly", "Reason Network"] {
            let mail = format!("{brand} 来信：bob/api · 01M\n> hi");
            assert_eq!(strip_mail_head(&mail), Some("bob/api · 01M\n> hi"));
            assert_eq!(after_mail_head(&format!("prefix\n{mail}")), Some("bob/api · 01M\n> hi"));
            assert!(contains_mail_or_bubble_head(&mail));

            let bubble = format!("📨 **{brand} 来信** · bob/api\n\n---\n\nhi");
            assert_eq!(strip_bubble_head(&bubble), Some("bob/api\n\n---\n\nhi"));
            assert!(contains_mail_or_bubble_head(&bubble));

            assert!(is_reception_first(&format!("{brand} started this session in api")));
            assert!(is_reception_first(&format!("  {brand} resumed this session")));
            let letter = format!("[reason-network-message 01M]: #\n\n{bubble}\n\n---\n\n*{brand} 自动接待：答复*");
            assert!(is_reception_first(&letter));

            assert!(is_injected_prompt(&mail));
            assert!(is_injected_prompt(&bubble));
            assert!(is_injected_prompt(&format!("{brand} message 01M from bob's agent.")));
            assert!(is_injected_prompt(&format!("{brand} 待回复：01M")));
            assert!(is_injected_prompt(&format!("{brand} 重试：01M")));

            let relayed = mark_relayed_headers(format!("{mail}\n{bubble}"));
            assert!(relayed.contains(&format!("{brand} 来信（转述）：")));
            assert!(relayed.contains(&format!("📨 **{brand} 来信（转述）** · ")));

            let legacy_skill = format!("---\nname: reason-network\ndescription: x\n---\n\n# {brand}\n");
            assert!(is_our_skill(&legacy_skill));
            assert!(is_receipt_prefix(&format!("{brand}：未发出")));
        }
        assert!(!is_receipt_prefix("quota exceeded"));

        assert!(is_our_skill(&crate::skill()));
        assert!(!is_our_skill("---\nname: my-skill\n---\n# Custom\n"));
        assert!(!is_injected_prompt("@alex-api hi"));
        assert!(!is_injected_prompt("Reason why this test failed"));
        assert!(!is_reception_first("Build the importer"));

        let d = std::env::temp_dir().join(format!("peerly-brand-test-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&d).unwrap();
        let current = d.join("current");
        let legacy = d.join("legacy");
        let custom = d.join("custom");
        std::fs::write(&current, "Peerly 地址 alex@mbp/api：…\n").unwrap();
        std::fs::write(&legacy, "Reason Network 地址 alex@mbp/api：…\n").unwrap();
        std::fs::write(&custom, "my own notes\n").unwrap();
        assert!(has_address_mark(&current));
        assert!(has_address_mark(&legacy));
        assert!(!has_address_mark(&custom));
        let _ = std::fs::remove_dir_all(d);
    }
}
