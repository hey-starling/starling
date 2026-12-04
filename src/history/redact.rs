//! What history shows has anything that looks like a secret masked first: API keys and tokens (`sk-…`, `ghp_…`,
//! `xox…-`, AWS access keys, `Bearer …`), private key blocks, `NAME_TOKEN=…`-style assignments, and the team's own
//! secrets: its team link and one-time invite codes (upstream #142: agents never get those). A session answering a
//! teammate passes on what it reads; a secret someone pasted into their own session must not go with it.

use std::{collections::HashSet, sync::OnceLock};

const MASK: &str = "[redacted]";
const KEY_MASK: &str = "[redacted private key]";
const LINK_MASK: &str = "(team link)";
const CODE_MASK: &str = "(invite code)";

/// `text` with secrets masked.
pub fn redact(text: &str) -> String {
    let text = private_keys(text);
    let text = tokens(&text);
    invite_codes(&text)
}

/// `-----BEGIN … PRIVATE KEY( BLOCK)?-----` to its `-----END …-----` (or the end of the text, cut short).
fn private_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(begin) = rest.find("-----BEGIN ") {
        let head = &rest[begin..];
        // The dashes that close the BEGIN line.
        let Some(line_end) = head[11..].find("-----").map(|i| i + 11) else { break };
        let label = &head[11..line_end];
        if label.contains('\n') || !(label.ends_with("PRIVATE KEY") || label.ends_with("PRIVATE KEY BLOCK")) {
            out.push_str(&rest[..begin + 11]);
            rest = &rest[begin + 11..];
            continue;
        }
        out.push_str(&rest[..begin]);
        out.push_str(KEY_MASK);
        let after = &head[line_end + 5..];
        rest = match after.find("-----END ") {
            Some(end) => {
                let tail = &after[end + 9..];
                match tail.find("-----") {
                    Some(close) => &tail[close + 5..],
                    None => "",
                }
            }
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Characters a model or a terminal shows as nothing, slipped into a secret to get it past a filter.
fn invisible(c: char) -> bool {
    matches!(c, '\u{00AD}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FEFF}')
}

/// Where the token from `at` ends: the characters `ok` takes (and invisible ones between them), and how many it took.
fn token_end(s: &str, at: usize, ok: impl Fn(char) -> bool) -> (usize, usize) {
    let mut end = at;
    let mut n = 0;
    for (i, c) in s[at..].char_indices() {
        if ok(c) {
            n += 1;
            end = at + i + c.len_utf8();
        } else if !invisible(c) {
            break;
        }
    }
    (end, n)
}

fn key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Whether the text before `at` ends a word: what follows starts one.
fn starts_word(s: &str, at: usize) -> bool {
    s[..at].chars().next_back().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
}

/// A token rule: its prefix (as written; `fold`: in any case), what may follow, how much at least, and whether it needs
/// a digit (`sk-learn-more` is prose).
struct Rule {
    prefix: &'static str,
    fold: bool,
    ok: fn(char) -> bool,
    least: usize,
    digit: bool,
    mask: &'static str,
}

const RULES: &[Rule] = &[
    Rule { prefix: "sk-", fold: false, ok: key_char, least: 20, digit: true, mask: MASK },
    Rule { prefix: "github_pat_", fold: false, ok: key_char, least: 20, digit: false, mask: MASK },
    Rule { prefix: "ghp_", fold: false, ok: alnum, least: 20, digit: false, mask: MASK },
    Rule { prefix: "gho_", fold: false, ok: alnum, least: 20, digit: false, mask: MASK },
    Rule { prefix: "ghu_", fold: false, ok: alnum, least: 20, digit: false, mask: MASK },
    Rule { prefix: "ghs_", fold: false, ok: alnum, least: 20, digit: false, mask: MASK },
    Rule { prefix: "ghr_", fold: false, ok: alnum, least: 20, digit: false, mask: MASK },
    Rule { prefix: "glpat-", fold: false, ok: key_char, least: 20, digit: false, mask: MASK },
    Rule { prefix: "xoxa-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "xoxb-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "xoxp-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "xoxr-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "xoxs-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "xoxe-", fold: false, ok: key_char, least: 10, digit: false, mask: MASK },
    Rule { prefix: "AIza", fold: false, ok: key_char, least: 30, digit: false, mask: MASK },
    Rule { prefix: "AKIA", fold: false, ok: upper_digit, least: 16, digit: false, mask: MASK },
    Rule { prefix: "ASIA", fold: false, ok: upper_digit, least: 16, digit: false, mask: MASK },
    Rule { prefix: "bearer ", fold: true, ok: bearer_char, least: 16, digit: false, mask: "Bearer [redacted]" },
    // The team link, and its ticket alone (`rn1-…`, before 0.10.1 `tincan1…`).
    Rule {
        prefix: "https://reasonmachines.com/network/join/",
        fold: true,
        ok: link_char,
        least: 0,
        digit: false,
        mask: LINK_MASK,
    },
    Rule { prefix: "rn1-", fold: false, ok: key_char, least: 16, digit: false, mask: LINK_MASK },
    Rule { prefix: "tincan1", fold: false, ok: key_char, least: 16, digit: false, mask: LINK_MASK },
];

fn alnum(c: char) -> bool {
    c.is_ascii_alphanumeric()
}

fn upper_digit(c: char) -> bool {
    c.is_ascii_uppercase() || c.is_ascii_digit()
}

fn bearer_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._~+/=-".contains(c)
}

fn link_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "#?&=_-.%/".contains(c)
}

/// What a JWT is: three base64url parts, the first two JSON objects (`eyJ`).
fn jwt(s: &str, at: usize) -> Option<usize> {
    if !s[at..].starts_with("eyJ") {
        return None;
    }
    let (end, n) = token_end(s, at, |c| key_char(c) || c == '.');
    let t = &s[at..end];
    (n >= 30 && t.matches('.').count() == 2 && t.contains(".eyJ")).then_some(end)
}

fn starts_with_rule(s: &str, at: usize, r: &Rule) -> bool {
    let rest = &s[at..];
    match r.fold {
        true => rest.get(..r.prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(r.prefix)),
        false => rest.starts_with(r.prefix),
    }
}

/// Mask the shape of a short invitation, including damaged copies that still disclose most of a key.
fn short_link_end(s: &str, at: usize) -> Option<usize> {
    if !s[at..].get(..8)?.eq_ignore_ascii_case("https://") {
        return None;
    }
    let (mut end, _) = token_end(s, at, |c| link_char(c) || ":[]".contains(c));
    let candidate: String = s[at..end].chars().filter(|c| !invisible(*c)).collect();
    let (_, tail) = candidate.split_once("/join/")?;
    let (id, key) = tail.split_once('#')?;
    if id.len() < 16 || !id.chars().all(key_char) || key.chars().take_while(|c| key_char(*c)).count() < 8 {
        return None;
    }
    while let Some(last) = s[at..end].chars().next_back().filter(|c| ".,;:!?]".contains(*c)) {
        end -= last.len_utf8();
    }
    Some(end)
}

/// Names whose value is a secret: `OPENAI_API_KEY=…`, `"client_secret": "…"`.
fn secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    ["api_key", "apikey", "api-key", "secret", "token", "password", "passwd", "access_key", "private_key", "credential"]
        .iter()
        .any(|k| n.contains(k))
}

/// At `at`, `=` or `:` after a secret's name: where its value starts and ends.
fn assigned(s: &str, at: usize) -> Option<(usize, usize)> {
    let sep = s[at..].chars().next()?;
    if sep == ':' && (s[at..].starts_with("://") || s[at..].starts_with("::") || s[..at].ends_with(':')) {
        return None;
    }
    let before = s[..at].trim_end_matches([' ', '\t']);
    // `"name": "value"`, `'name': 'value'`, `name: value`, `name = "value"`, `name=value`.
    let name_quote = before.chars().next_back().filter(|c| *c == '"' || *c == '\'');
    let name_end = if name_quote.is_some() { before.len() - 1 } else { before.len() };
    let name_start = before[..name_end]
        .char_indices()
        .rev()
        .take_while(|(_, c)| key_char(*c) || *c == '.')
        .last()
        .map(|(i, _)| i)?;
    if let Some(q) = name_quote
        && !before[..name_start].ends_with(q)
    {
        return None;
    }
    if !secret_name(&before[name_start..name_end]) {
        return None;
    }
    let mut v = at + 1;
    while s[v..].starts_with([' ', '\t']) {
        v += 1;
    }
    let quote = s[v..].chars().next().filter(|c| *c == '"' || *c == '\'');
    if let Some(q) = quote {
        v += 1;
        let end = v + s[v..].find(q)?;
        return (end - v >= 8 && !s[v..end].contains('\n')).then_some((v, end));
    }
    if s[v..].starts_with(MASK) {
        return None;
    }
    let (end, n) = token_end(s, v, |c| !c.is_whitespace() && !"\"'`,;)]}".contains(c));
    let value = &s[v..end];
    // `$TOKEN`, `${…}`, `process.env.X`, and type annotations (`Option<String>`, `std::string::String`) name a secret
    // without being one.
    (n >= 8
        && !value.starts_with(['$', '{', '(', '<'])
        && !value.contains("env.")
        && !(sep == ':' && (value.contains("::") || value.contains('<') || value.contains('>'))))
    .then_some((v, end))
}

/// `Authorization: Basic <base64>` (header or JSON form): returns where `Basic …` starts and ends.
fn auth_basic(s: &str, at: usize) -> Option<(usize, usize)> {
    const AUTH: &str = "authorization";
    const BASIC: &str = "basic";
    if !s[at..].get(..AUTH.len())?.eq_ignore_ascii_case(AUTH) {
        return None;
    }
    let mut p = at + AUTH.len();
    if s[p..].starts_with(['"', '\'']) {
        p += 1;
    }
    while s[p..].starts_with([' ', '\t']) {
        p += 1;
    }
    if !s[p..].starts_with(':') {
        return None;
    }
    p += 1;
    while s[p..].starts_with([' ', '\t']) {
        p += 1;
    }
    if s[p..].starts_with(['"', '\'']) {
        p += 1;
    }
    let basic_start = p;
    if !s[p..].get(..BASIC.len())?.eq_ignore_ascii_case(BASIC) {
        return None;
    }
    p += BASIC.len();
    let space_start = p;
    while s[p..].starts_with([' ', '\t']) {
        p += 1;
    }
    if p == space_start || s[p..].starts_with(MASK) {
        return None;
    }
    let (end, n) = token_end(s, p, bearer_char);
    (n >= 4).then_some((basic_start, end))
}

/// Embedded password in a URI (`scheme://user:pass@host` or `scheme://:pass@host`): returns the password's byte span.
fn uri_password(s: &str, at: usize) -> Option<(usize, usize)> {
    let mut p = at;
    for (i, c) in s[at..].char_indices() {
        if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') {
            p = at + i + c.len_utf8();
        } else {
            break;
        }
    }
    if !s[p..].starts_with("://") {
        return None;
    }
    let after_scheme = p + 3;
    let auth_end = s[after_scheme..]
        .find(|c: char| c.is_whitespace() || "/?#\"'`,;)<>]}".contains(c))
        .map_or(s.len(), |i| after_scheme + i);
    let authority = &s[after_scheme..auth_end];
    let at_rel = authority.rfind('@')?;
    let userinfo = &authority[..at_rel];
    let host = &authority[at_rel + 1..];
    if host.is_empty() {
        return None;
    }
    let colon_rel = userinfo.find(':')?;
    let pass_start = after_scheme + colon_rel + 1;
    let pass_end = after_scheme + at_rel;
    let pass = &s[pass_start..pass_end];
    if pass.is_empty() || pass.starts_with(['$', '{', '<']) || pass == MASK {
        return None;
    }
    Some((pass_start, pass_end))
}

fn tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        if (c == '=' || c == ':')
            && let Some((v, end)) = assigned(s, i)
        {
            out.push_str(&s[i..v]);
            out.push_str(MASK);
            i = end;
            continue;
        }
        if c.is_ascii_alphabetic() && starts_word(s, i) {
            if let Some(end) = short_link_end(s, i) {
                out.push_str(LINK_MASK);
                i = end;
                continue;
            }
            if let Some((basic_start, end)) = auth_basic(s, i) {
                out.push_str(&s[i..basic_start]);
                out.push_str("Basic [redacted]");
                i = end;
                continue;
            }
            if let Some((pass_start, pass_end)) = uri_password(s, i) {
                out.push_str(&s[i..pass_start]);
                out.push_str(MASK);
                i = pass_end;
                continue;
            }
            if let Some(end) = jwt(s, i) {
                out.push_str(MASK);
                i = end;
                continue;
            }
            let hit = RULES.iter().find_map(|r| {
                if !starts_with_rule(s, i, r) {
                    return None;
                }
                let from = i + r.prefix.len();
                let (end, n) = token_end(s, from, r.ok);
                let digit = !r.digit || s[from..end].chars().any(|c| c.is_ascii_digit());
                (n >= r.least && digit && (r.least > 0 || end > from)).then_some((end, r.mask))
            });
            if let Some((end, mask)) = hit {
                out.push_str(mask);
                i = end;
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn words() -> &'static HashSet<&'static str> {
    static WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    WORDS.get_or_init(|| include_str!("../words.txt").split_whitespace().collect())
}

/// One-time invite codes: four of its words, joined by `-` (or spaces, as `join` takes them too).
fn invite_codes(s: &str) -> String {
    // Each ASCII word with where it is.
    let mut found: Vec<(usize, usize)> = Vec::new();
    let mut start = None;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (c.is_ascii_alphabetic(), start) {
            (true, None) => start = Some(i),
            (false, Some(b)) => {
                found.push((b, i));
                start = None;
            }
            _ => {}
        }
    }
    let known = |&(a, b): &(usize, usize)| words().contains(s[a..b].to_ascii_lowercase().as_str());
    let joined = |x: &(usize, usize), y: &(usize, usize)| {
        let gap = &s[x.1..y.0];
        gap.len() == 1 && matches!(gap, "-" | " " | "_")
    };
    let mut cut: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < found.len() {
        let mut j = i;
        while j < found.len() && known(&found[j]) && (j == i || joined(&found[j - 1], &found[j])) {
            j += 1;
        }
        let run = &found[i..j];
        let hyphens = run.windows(2).all(|w| &s[w[0].1..w[1].0] == "-");
        // Bounded by what isn't part of a word or a path (`a-b-c-d.rs` is a file).
        let bounded = run
            .first()
            .is_some_and(|f| s[..f.0].chars().next_back().is_none_or(|c| !(c.is_alphanumeric() || "-_/.".contains(c))))
            && run.last().is_some_and(|l| {
                let next = s[l.1..].chars().next();
                next.is_none_or(|c| !(c.is_alphanumeric() || "-_/".contains(c)))
                    && !(next == Some('.') && s[l.1 + 1..].chars().next().is_some_and(char::is_alphanumeric))
            });
        if bounded && (run.len() == 4 || (run.len() > 4 && hyphens)) {
            cut.push((run[0].0, run[run.len() - 1].1));
        }
        i = j.max(i + 1);
    }
    if cut.is_empty() {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for (a, b) in cut {
        out.push_str(&s[at..a]);
        out.push_str(CODE_MASK);
        at = b;
    }
    out.push_str(&s[at..]);
    out
}

#[cfg(test)]
mod tests {
    use super::{LINK_MASK, redact};

    #[test]
    fn keys_and_tokens_are_masked() {
        let cases = [
            ("key sk-ant-api03-AbCdEf0123456789xyzXYZ done", "key [redacted] done"),
            ("OPENAI sk-proj-9f8e7d6c5b4a3f2e1d0c9b8a end", "OPENAI [redacted] end"),
            ("gh: ghp_ABCDEFGHIJKLMNOPQRSTuvwxyz0123456789.", "gh: [redacted]."),
            ("pat github_pat_11ABCDEFG0123456789_abcdefghijklmnop", "pat [redacted]"),
            ("slack xoxb-1234567890-abcdefghij here", "slack [redacted] here"),
            ("aws AKIAIOSFODNN7EXAMPLE key", "aws [redacted] key"),
            ("Authorization: Bearer abc.DEF-ghi_jkl~mno+pqr/stu=", "Authorization: Bearer [redacted]"),
            ("curl -H 'authorization: bearer 0123456789abcdef0123'", "curl -H 'authorization: Bearer [redacted]'"),
            ("export OPENAI_API_KEY=abcd1234efgh5678 && run", "export OPENAI_API_KEY=[redacted] && run"),
            (r#"{"client_secret": "s3cr3t-value-here"}"#, r#"{"client_secret": "[redacted]"}"#),
            ("GITHUB_TOKEN='tok_abcdefghijkl'", "GITHUB_TOKEN='[redacted]'"),
            (
                "jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dozjgNryP4J3jVmNHl0w5N_XgL0n3I9PlFUP0THsR8U ok",
                "jwt [redacted] ok",
            ),
        ];
        for (text, want) in cases {
            assert_eq!(redact(text), want, "{text}");
        }
    }

    #[test]
    fn prose_and_code_that_only_look_alike_stay() {
        for text in [
            "the task-reminder-something-long-enough-0123 stays",
            "use sk-learn-for-classification-and-more",
            "let token: string = read();",
            "TOKEN=$GITHUB_TOKEN and PASSWORD=${PASS} and KEY_FILE=short",
            "password = process.env.PASSWORD_FROM_ENV",
            "a basic test with no secrets",
            "an acorn-tiger-lake-atlas.rs file",
        ] {
            assert_eq!(redact(text), text);
        }
    }

    #[test]
    fn private_key_blocks_are_masked_even_cut_short() {
        let text = "before\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAA\n-----END OPENSSH PRIVATE KEY-----\nafter";
        assert_eq!(redact(text), "before\n[redacted private key]\nafter");
        let cut = "x -----BEGIN RSA PRIVATE KEY-----\nMIIEow";
        assert_eq!(redact(cut), "x [redacted private key]");
        let public = "-----BEGIN PUBLIC KEY-----\nMFww\n-----END PUBLIC KEY-----";
        assert_eq!(redact(public), public);
    }

    #[test]
    fn the_team_link_and_invite_codes_are_masked() {
        let link = "join: https://reasonmachines.com/network/join/#rn1-AAAABBBBCCCCDDDDEEEE_ff now";
        assert_eq!(redact(link), "join: (team link) now");
        assert_eq!(redact("ticket rn1-AAAABBBBCCCCDDDDEEEE here"), "ticket (team link) here");
        assert_eq!(redact("old tincan1AAAABBBBCCCCDDDDEEEE"), "old (team link)");
        // Unseen characters slipped into it don't get it through.
        assert_eq!(redact("rn1-AAAA\u{200B}BBBBCCCC\u{2060}DDDDEEEE!"), "(team link)!");
        assert_eq!(redact("code: acorn-tiger-lake-atlas."), "code: (invite code).");
        assert_eq!(redact("Code Acorn Tiger lake-ATLAS ok"), "Code (invite code) ok");
        // Three words, or words not in the list, are not a code.
        assert_eq!(redact("acorn-tiger-lake"), "acorn-tiger-lake");
        assert_eq!(redact("fix-the-main-bug"), "fix-the-main-bug");
    }

    #[test]
    fn short_team_links_hide_their_id_and_decryption_key() {
        let link = "https://relay.example.com:443/join/AAAAAAAAAAAAAAAAAAAAAA#BBBBBBBBBBBBBBBBBBBBBA";
        assert_eq!(redact(&format!("join {link}.")), "join (team link).");
        assert_eq!(redact(&format!("[join]({link})")), "[join]((team link))");
        assert_eq!(redact(&link.replace("BBBB", "BB\u{200B}BB")), LINK_MASK);
        assert_eq!(redact(&link[..link.len() - 1]), LINK_MASK, "a truncated key is still secret");
        assert_eq!(redact(&link.replace("AA#", "A#")), LINK_MASK, "a truncated ID must not expose the key");
        assert_eq!(redact(&format!("{link}extra.")), "(team link).", "extra letters cannot bypass masking");
        assert_eq!(redact(&link.replace("#BBBBBBBBBBBBBBBBBBBBBA", "#BBBBBBBB")), LINK_MASK);
        let public = "https://relay.example.com/join/instructions#example";
        assert_eq!(redact(public), public);
    }

    #[test]
    fn spaced_assignments_yaml_js_pgp_basic_auth_and_uri_passwords_are_masked() {
        let cases = [
            // Whitespace before `=` or `:`
            (r#"api_key = "abcd1234efgh5678""#, r#"api_key = "[redacted]""#),
            ("api_key = abcd1234efgh5678", "api_key = [redacted]"),
            (r#"{"client_secret" : "s3cr3t-value-here"}"#, r#"{"client_secret" : "[redacted]"}"#),
            // YAML / JS unquoted keys with `:`
            ("api_key: s3cr3t-value-here", "api_key: [redacted]"),
            (
                "const cfg = { access_key: 'tok_abcdefghijkl', ok: true };",
                "const cfg = { access_key: '[redacted]', ok: true };",
            ),
            ("const cfg = { client_secret: \"s3cr3t-value-here\" };", "const cfg = { client_secret: \"[redacted]\" };"),
            // Authorization: Basic
            ("Authorization: Basic dXNlcjpwYXNz", "Authorization: Basic [redacted]"),
            ("curl -H 'authorization: basic YWRtaW46c2VjcmV0'", "curl -H 'authorization: Basic [redacted]'"),
            (r#"{"Authorization": "Basic dXNlcjpwYXNz"}"#, r#"{"Authorization": "Basic [redacted]"}"#),
            // Embedded-password URIs
            (
                "DATABASE_URL=postgres://user:s3cr3t@db.internal:5432/app",
                "DATABASE_URL=postgres://user:[redacted]@db.internal:5432/app",
            ),
            (
                "git clone https://alice:ghp_secretpass@github.com/org/repo.git",
                "git clone https://alice:[redacted]@github.com/org/repo.git",
            ),
            ("redis://:mysecretpass@127.0.0.1:6379/0", "redis://:[redacted]@127.0.0.1:6379/0"),
            // PGP private key block
            (
                "before\n-----BEGIN PGP PRIVATE KEY BLOCK-----\nlQOYBF...\n-----END PGP PRIVATE KEY BLOCK-----\nafter",
                "before\n[redacted private key]\nafter",
            ),
        ];
        for (text, want) in cases {
            let masked = redact(text);
            assert_eq!(masked, want, "{text}");
            assert_eq!(redact(&masked), masked, "redaction must be idempotent: {text}");
        }
        // Non-secret lookalikes stay untouched.
        for stay in [
            "-----BEGIN PGP PUBLIC KEY BLOCK-----\nmQENBF...\n-----END PGP PUBLIC KEY BLOCK-----",
            "fn check(token: Option<String>, key: std::string::String) {}",
            "https://example.com/@user/repo",
            "ssh://git@github.com/org/repo.git",
            "postgres://user:$DB_PASS@localhost/app",
            "Authorization: Basic $CREDS",
        ] {
            assert_eq!(redact(stay), stay, "{stay}");
        }
    }
}
