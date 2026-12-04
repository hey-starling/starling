//! Chinese characters' readings beside deunicode's. `util::slug` goes by deunicode, which is what every engine so far
//! made names with (so it stays), and which reads some common characters wrongly (`汉` as `yi`, `沈` as `chen`) and
//! gives one reading of those with more (`曾`: `ceng`, and as a surname `zeng`). A name written in Chinese may have been
//! given a slug with any of them, by an engine or by hand: [`spellings`] are all of them, to find it by and tell it by.
//!
//! The readings are mozillazg/pinyin-data's (MIT), only where they aren't deunicode's: `pinyin.txt`, about 30 KB.

use std::{collections::HashMap, sync::OnceLock};

const TABLE: &str = include_str!("pinyin.txt");

/// At most this many spellings of a name.
const MOST: usize = 64;

/// A character's readings beside deunicode's: its usual one first, where deunicode gives another.
fn more(c: char) -> &'static [&'static str] {
    static MORE: OnceLock<HashMap<char, Vec<&'static str>>> = OnceLock::new();
    let all = MORE.get_or_init(|| {
        let mut all: HashMap<char, Vec<&str>> = HashMap::new();
        for line in TABLE.lines().filter(|l| !l.starts_with('#')) {
            let Some(at) = line.find(['=', ' ']) else { continue };
            let (reading, usual) = (&line[..at], line[at..].starts_with('='));
            for c in line[at + 1..].chars() {
                let of = all.entry(c).or_default();
                if usual { of.insert(0, reading) } else { of.push(reading) }
            }
        }
        all
    });
    all.get(&c).map_or(&[], Vec::as_slice)
}

/// Every slug `written` may have been given: `util::slug`'s first (deunicode's readings, as every engine so far made
/// them), then with its Chinese characters read every other way they can be, usual readings first; at most `MOST`.
pub fn spellings(written: &str) -> Vec<String> {
    let mut texts = vec![String::new()];
    for c in written.chars() {
        let more = more(c);
        if more.is_empty() {
            texts.iter_mut().for_each(|t| t.push(c));
            continue;
        }
        let mut read = Vec::new();
        for t in &texts {
            // Each reading as deunicode writes one: a word of its own.
            read.push(format!("{t}{c}"));
            read.extend(more.iter().map(|r| format!("{t} {r} ")));
        }
        read.truncate(MOST);
        texts = read;
    }
    let mut out: Vec<String> = Vec::new();
    for s in texts.iter().map(|t| crate::util::slug(t)) {
        if !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// A character's usual reading where deunicode gives another (`<reading>=` in the table): `汉` is `han`, not `yi`.
fn usual_reading(c: char) -> Option<&'static str> {
    static USUAL: OnceLock<HashMap<char, &'static str>> = OnceLock::new();
    let usual = USUAL.get_or_init(|| {
        let mut usual = HashMap::new();
        for line in TABLE.lines().filter(|l| !l.starts_with('#')) {
            if let Some((reading, chars)) = line.split_once('=') {
                for c in chars.chars() {
                    usual.insert(c, reading);
                }
            }
        }
        usual
    });
    usual.get(&c).copied()
}

/// Surnames read otherwise as surnames than as words (`曾` is `zeng` as a surname, `ceng` in `曾经`), the two-character
/// ones first. Only at the start of a name; `乐` is left out, read either way as a surname.
const SURNAMES: &[(&str, &str)] = &[
    ("尉迟", "yu chi"),
    ("万俟", "mo qi"),
    ("长孙", "zhang sun"),
    ("澹台", "tan tai"),
    ("曾", "zeng"),
    ("单", "shan"),
    ("解", "xie"),
    ("仇", "qiu"),
    ("朴", "piao"),
    ("区", "ou"),
    ("查", "zha"),
    ("覃", "qin"),
    ("缪", "miao"),
    ("盖", "ge"),
    ("召", "shao"),
    ("种", "chong"),
    ("翟", "zhai"),
];

/// A person's name as teammates will see it, from how it is written: a Chinese surname read as a surname, the other
/// Chinese characters by their usual readings (deunicode's where it has them right), everything else as `util::slug`
/// spells it. What joining a team calls a person; the person sees it and may change it first.
pub fn name(written: &str) -> String {
    let written = written.trim_start();
    let (lead, rest) = match SURNAMES.iter().find(|(s, _)| written.starts_with(s)) {
        Some((s, reading)) => (format!(" {reading} "), &written[s.len()..]),
        None => (String::new(), written),
    };
    let text: String =
        rest.chars().map(|c| usual_reading(c).map_or_else(|| c.to_string(), |r| format!(" {r} "))).collect();
    crate::util::slug(&(lead + &text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chinese_name_is_spelled_every_way_its_characters_read_deunicodes_first() {
        // deunicode reads 汉 as `yi`: names made so far have it, so it comes first; then as it is read.
        assert_eq!(spellings("陈汉斌"), ["chen-yi-bin", "chen-han-bin"]);
        assert_eq!(spellings("曾春林")[..2], ["ceng-chun-lin".to_string(), "zeng-chun-lin".to_string()]);
        for (written, name) in
            [("沈", "shen"), ("万", "wan"), ("宁", "ning"), ("叶", "ye"), ("单", "shan"), ("吕", "lv")]
        {
            let all = spellings(written);
            assert!(all.len() > 1 && all.contains(&name.to_string()), "{written}: {all:?}");
        }
        // What has one reading, or isn't Chinese, is spelled as `util::slug` spells it.
        for written in ["春林", "chunlin", "José"] {
            assert_eq!(spellings(written), [crate::util::slug(written)], "{written}");
        }
        assert_eq!(spellings("api 审查"), ["api-shen-cha", "api-shen-chai", "api-shen-zha"]);
        // However many readings, a bounded number of spellings.
        assert!(spellings(&"重长行乐".repeat(10)).len() <= MOST);
    }

    /// Writes `pinyin.txt` from pinyin-data's (`PINYIN_DATA`, its `pinyin.txt`), against the deunicode this builds
    /// with: `PINYIN_DATA=<path> cargo test --locked -- --ignored write_the_table`.
    #[test]
    #[ignore]
    fn write_the_table() {
        let data = std::fs::read_to_string(std::env::var("PINYIN_DATA").unwrap()).unwrap();
        let toneless = |r: &str| -> String {
            r.chars()
                .map(|c| match c {
                    'ā' | 'á' | 'ǎ' | 'à' => 'a',
                    'ē' | 'é' | 'ě' | 'è' | 'ê' | 'ế' | 'ề' => 'e',
                    'ī' | 'í' | 'ǐ' | 'ì' => 'i',
                    'ō' | 'ó' | 'ǒ' | 'ò' => 'o',
                    'ū' | 'ú' | 'ǔ' | 'ù' => 'u',
                    'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' | 'ü' => 'v',
                    'ń' | 'ň' | 'ǹ' => 'n',
                    'ḿ' => 'm',
                    c => c,
                })
                .filter(char::is_ascii_lowercase)
                .collect()
        };
        // Reading → its characters: those it is the usual reading of where deunicode gives another, and the rest.
        let (mut usual, mut other) =
            (std::collections::BTreeMap::<String, String>::new(), std::collections::BTreeMap::<String, String>::new());
        for line in data.lines() {
            let Some((code, rest)) = line.strip_prefix("U+").and_then(|l| l.split_once(':')) else { continue };
            let Some(c) = u32::from_str_radix(code, 16).ok().and_then(char::from_u32) else { continue };
            if !('\u{3400}'..='\u{9fff}').contains(&c) {
                continue;
            }
            let theirs = deunicode::deunicode_char(c).unwrap_or_default().trim().to_lowercase();
            let mut readings: Vec<String> = Vec::new();
            for r in rest.split('#').next().unwrap_or_default().split(',').map(|r| toneless(r.trim())) {
                if !r.is_empty() && !readings.contains(&r) {
                    readings.push(r);
                }
            }
            for (i, r) in readings.into_iter().enumerate().filter(|(_, r)| *r != theirs) {
                (if i == 0 { &mut usual } else { &mut other }).entry(r).or_default().push(c);
            }
        }
        let mut out = String::from(
            "# Chinese characters' readings beside deunicode's (src/pinyin.rs), from mozillazg/pinyin-data's pinyin.txt\n\
             # (https://github.com/mozillazg/pinyin-data, 9d05c9e29cb6; MIT License, Copyright (c) 2016 mozillazg).\n\
             # `<reading>=<characters>`: their usual reading, where deunicode gives another. `<reading> <characters>`:\n\
             # another they have. Written by `PINYIN_DATA=<pinyin.txt> cargo test --locked -- --ignored write_the_table`.\n",
        );
        for (r, chars) in &usual {
            out += &format!("{r}={chars}\n");
        }
        for (r, chars) in &other {
            out += &format!("{r} {chars}\n");
        }
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/src/pinyin.txt"), out).unwrap();
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    #[test]
    fn a_persons_name_is_read_as_a_name() {
        // deunicode reads 汉 as `yi`: a new user's 陈汉斌 became chen-yi-bin.
        assert_eq!(crate::util::slug("陈汉斌"), "chen-yi-bin");
        assert_eq!(name("陈汉斌"), "chen-han-bin");
        assert_eq!(name("陈汉斌的个人电脑"), "chen-han-bin-de-ge-ren-dian-nao");
        // Surnames read as surnames, at the start only.
        for (written, read) in [
            ("曾春林", "zeng-chun-lin"),
            ("单田芳", "shan-tian-fang"),
            ("解缙", "xie-jin"),
            ("仇英", "qiu-ying"),
            ("朴树", "piao-shu"),
            ("区家麟", "ou-jia-lin"),
            ("查良镛", "zha-liang-yong"),
            ("覃晓", "qin-xiao"),
            ("缪杰", "miao-jie"),
            ("尉迟恭", "yu-chi-gong"),
            ("万俟卨", "mo-qi-xie"),
            ("沈从文", "shen-cong-wen"),
        ] {
            assert_eq!(name(written), read, "{written}");
        }
        assert_eq!(name("我曾经"), "wo-ceng-jing", "曾 in a word is ceng");
        // Not Chinese: as `util::slug` has it.
        for written in ["alice", "Bob Smith", "José", "chunlin", "  陈汉斌 "] {
            assert_eq!(name(written), crate::util::slug(&name(written)), "{written}: a slug");
        }
        assert_eq!(name("Bob Smith"), "bob-smith");
        assert_eq!(name("José"), "jose");
        assert_eq!(name("  陈汉斌 "), "chen-han-bin");
    }
}
