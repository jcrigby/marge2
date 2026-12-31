//! Home Assistant–compatible slugification following `python-slugify`'s
//! legacy pipeline: quote normalization, NFKD + BMP transliteration,
//! HTML4/decimal/hex entity decoding, NFKD, lowercasing, number-comma
//! elision, and `_` collapsing.

use unicode_normalization::UnicodeNormalization;

/// HTML4 `html.entities.name2codepoint` table (252 entries, sorted by name).
const HTML_ENTITIES: [(&str, char); 252] = [
    ("AElig", '\u{00c6}'), ("Aacute", '\u{00c1}'), ("Acirc", '\u{00c2}'), ("Agrave", '\u{00c0}'), ("Alpha", '\u{0391}'), ("Aring", '\u{00c5}'),
    ("Atilde", '\u{00c3}'), ("Auml", '\u{00c4}'), ("Beta", '\u{0392}'), ("Ccedil", '\u{00c7}'), ("Chi", '\u{03a7}'), ("Dagger", '\u{2021}'),
    ("Delta", '\u{0394}'), ("ETH", '\u{00d0}'), ("Eacute", '\u{00c9}'), ("Ecirc", '\u{00ca}'), ("Egrave", '\u{00c8}'), ("Epsilon", '\u{0395}'),
    ("Eta", '\u{0397}'), ("Euml", '\u{00cb}'), ("Gamma", '\u{0393}'), ("Iacute", '\u{00cd}'), ("Icirc", '\u{00ce}'), ("Igrave", '\u{00cc}'),
    ("Iota", '\u{0399}'), ("Iuml", '\u{00cf}'), ("Kappa", '\u{039a}'), ("Lambda", '\u{039b}'), ("Mu", '\u{039c}'), ("Ntilde", '\u{00d1}'),
    ("Nu", '\u{039d}'), ("OElig", '\u{0152}'), ("Oacute", '\u{00d3}'), ("Ocirc", '\u{00d4}'), ("Ograve", '\u{00d2}'), ("Omega", '\u{03a9}'),
    ("Omicron", '\u{039f}'), ("Oslash", '\u{00d8}'), ("Otilde", '\u{00d5}'), ("Ouml", '\u{00d6}'), ("Phi", '\u{03a6}'), ("Pi", '\u{03a0}'),
    ("Prime", '\u{2033}'), ("Psi", '\u{03a8}'), ("Rho", '\u{03a1}'), ("Scaron", '\u{0160}'), ("Sigma", '\u{03a3}'), ("THORN", '\u{00de}'),
    ("Tau", '\u{03a4}'), ("Theta", '\u{0398}'), ("Uacute", '\u{00da}'), ("Ucirc", '\u{00db}'), ("Ugrave", '\u{00d9}'), ("Upsilon", '\u{03a5}'),
    ("Uuml", '\u{00dc}'), ("Xi", '\u{039e}'), ("Yacute", '\u{00dd}'), ("Yuml", '\u{0178}'), ("Zeta", '\u{0396}'), ("aacute", '\u{00e1}'),
    ("acirc", '\u{00e2}'), ("acute", '\u{00b4}'), ("aelig", '\u{00e6}'), ("agrave", '\u{00e0}'), ("alefsym", '\u{2135}'), ("alpha", '\u{03b1}'),
    ("amp", '\u{0026}'), ("and", '\u{2227}'), ("ang", '\u{2220}'), ("aring", '\u{00e5}'), ("asymp", '\u{2248}'), ("atilde", '\u{00e3}'),
    ("auml", '\u{00e4}'), ("bdquo", '\u{201e}'), ("beta", '\u{03b2}'), ("brvbar", '\u{00a6}'), ("bull", '\u{2022}'), ("cap", '\u{2229}'),
    ("ccedil", '\u{00e7}'), ("cedil", '\u{00b8}'), ("cent", '\u{00a2}'), ("chi", '\u{03c7}'), ("circ", '\u{02c6}'), ("clubs", '\u{2663}'),
    ("cong", '\u{2245}'), ("copy", '\u{00a9}'), ("crarr", '\u{21b5}'), ("cup", '\u{222a}'), ("curren", '\u{00a4}'), ("dArr", '\u{21d3}'),
    ("dagger", '\u{2020}'), ("darr", '\u{2193}'), ("deg", '\u{00b0}'), ("delta", '\u{03b4}'), ("diams", '\u{2666}'), ("divide", '\u{00f7}'),
    ("eacute", '\u{00e9}'), ("ecirc", '\u{00ea}'), ("egrave", '\u{00e8}'), ("empty", '\u{2205}'), ("emsp", '\u{2003}'), ("ensp", '\u{2002}'),
    ("epsilon", '\u{03b5}'), ("equiv", '\u{2261}'), ("eta", '\u{03b7}'), ("eth", '\u{00f0}'), ("euml", '\u{00eb}'), ("euro", '\u{20ac}'),
    ("exist", '\u{2203}'), ("fnof", '\u{0192}'), ("forall", '\u{2200}'), ("frac12", '\u{00bd}'), ("frac14", '\u{00bc}'), ("frac34", '\u{00be}'),
    ("frasl", '\u{2044}'), ("gamma", '\u{03b3}'), ("ge", '\u{2265}'), ("gt", '\u{003e}'), ("hArr", '\u{21d4}'), ("harr", '\u{2194}'),
    ("hearts", '\u{2665}'), ("hellip", '\u{2026}'), ("iacute", '\u{00ed}'), ("icirc", '\u{00ee}'), ("iexcl", '\u{00a1}'), ("igrave", '\u{00ec}'),
    ("image", '\u{2111}'), ("infin", '\u{221e}'), ("int", '\u{222b}'), ("iota", '\u{03b9}'), ("iquest", '\u{00bf}'), ("isin", '\u{2208}'),
    ("iuml", '\u{00ef}'), ("kappa", '\u{03ba}'), ("lArr", '\u{21d0}'), ("lambda", '\u{03bb}'), ("lang", '\u{2329}'), ("laquo", '\u{00ab}'),
    ("larr", '\u{2190}'), ("lceil", '\u{2308}'), ("ldquo", '\u{201c}'), ("le", '\u{2264}'), ("lfloor", '\u{230a}'), ("lowast", '\u{2217}'),
    ("loz", '\u{25ca}'), ("lrm", '\u{200e}'), ("lsaquo", '\u{2039}'), ("lsquo", '\u{2018}'), ("lt", '\u{003c}'), ("macr", '\u{00af}'),
    ("mdash", '\u{2014}'), ("micro", '\u{00b5}'), ("middot", '\u{00b7}'), ("minus", '\u{2212}'), ("mu", '\u{03bc}'), ("nabla", '\u{2207}'),
    ("nbsp", '\u{00a0}'), ("ndash", '\u{2013}'), ("ne", '\u{2260}'), ("ni", '\u{220b}'), ("not", '\u{00ac}'), ("notin", '\u{2209}'),
    ("nsub", '\u{2284}'), ("ntilde", '\u{00f1}'), ("nu", '\u{03bd}'), ("oacute", '\u{00f3}'), ("ocirc", '\u{00f4}'), ("oelig", '\u{0153}'),
    ("ograve", '\u{00f2}'), ("oline", '\u{203e}'), ("omega", '\u{03c9}'), ("omicron", '\u{03bf}'), ("oplus", '\u{2295}'), ("or", '\u{2228}'),
    ("ordf", '\u{00aa}'), ("ordm", '\u{00ba}'), ("oslash", '\u{00f8}'), ("otilde", '\u{00f5}'), ("otimes", '\u{2297}'), ("ouml", '\u{00f6}'),
    ("para", '\u{00b6}'), ("part", '\u{2202}'), ("permil", '\u{2030}'), ("perp", '\u{22a5}'), ("phi", '\u{03c6}'), ("pi", '\u{03c0}'),
    ("piv", '\u{03d6}'), ("plusmn", '\u{00b1}'), ("pound", '\u{00a3}'), ("prime", '\u{2032}'), ("prod", '\u{220f}'), ("prop", '\u{221d}'),
    ("psi", '\u{03c8}'), ("quot", '\u{0022}'), ("rArr", '\u{21d2}'), ("radic", '\u{221a}'), ("rang", '\u{232a}'), ("raquo", '\u{00bb}'),
    ("rarr", '\u{2192}'), ("rceil", '\u{2309}'), ("rdquo", '\u{201d}'), ("real", '\u{211c}'), ("reg", '\u{00ae}'), ("rfloor", '\u{230b}'),
    ("rho", '\u{03c1}'), ("rlm", '\u{200f}'), ("rsaquo", '\u{203a}'), ("rsquo", '\u{2019}'), ("sbquo", '\u{201a}'), ("scaron", '\u{0161}'),
    ("sdot", '\u{22c5}'), ("sect", '\u{00a7}'), ("shy", '\u{00ad}'), ("sigma", '\u{03c3}'), ("sigmaf", '\u{03c2}'), ("sim", '\u{223c}'),
    ("spades", '\u{2660}'), ("sub", '\u{2282}'), ("sube", '\u{2286}'), ("sum", '\u{2211}'), ("sup", '\u{2283}'), ("sup1", '\u{00b9}'),
    ("sup2", '\u{00b2}'), ("sup3", '\u{00b3}'), ("supe", '\u{2287}'), ("szlig", '\u{00df}'), ("tau", '\u{03c4}'), ("there4", '\u{2234}'),
    ("theta", '\u{03b8}'), ("thetasym", '\u{03d1}'), ("thinsp", '\u{2009}'), ("thorn", '\u{00fe}'), ("tilde", '\u{02dc}'), ("times", '\u{00d7}'),
    ("trade", '\u{2122}'), ("uArr", '\u{21d1}'), ("uacute", '\u{00fa}'), ("uarr", '\u{2191}'), ("ucirc", '\u{00fb}'), ("ugrave", '\u{00f9}'),
    ("uml", '\u{00a8}'), ("upsih", '\u{03d2}'), ("upsilon", '\u{03c5}'), ("uuml", '\u{00fc}'), ("weierp", '\u{2118}'), ("xi", '\u{03be}'),
    ("yacute", '\u{00fd}'), ("yen", '\u{00a5}'), ("yuml", '\u{00ff}'), ("zeta", '\u{03b6}'), ("zwj", '\u{200d}'), ("zwnj", '\u{200c}'),
];

fn lookup_html_entity(name: &str) -> Option<char> {
    HTML_ENTITIES.binary_search_by_key(&name, |(k, _)| k).ok().map(|i| HTML_ENTITIES[i].1)
}

/// Transliterate non-ASCII BMP characters matching `text-unidecode`
/// (which maps codepoints `> 0xFFFF`, such as emoji, to empty).
fn transliterate(text: &str) -> String {
    if text.is_ascii() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.nfkd() {
        if c.is_ascii() {
            out.push(c);
        } else if (c as u32) <= 0xFFFF {
            out.push_str(unidecode::unidecode_char(c));
        }
    }
    out
}

/// Decode `&name;` HTML4 entities, `&#digits;` decimal refs, and `&#xhex;` hex refs
/// following `slugify._legacy._decode_entities` (all-or-nothing per numeric kind).
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    // 1. Named HTML4 entities.
    let mut s = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        s.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';')
            && let Some(ch) = lookup_html_entity(&after[..semi])
        {
            s.push(ch);
            rest = &after[semi + 1..];
        } else {
            s.push('&');
            rest = after;
        }
    }
    s.push_str(rest);

    // 2. Decimal `&#(\d+);` (all-or-nothing on invalid codepoint/overflow).
    s = decode_numeric(&s, false);
    // 3. Hex `&#x([\da-fA-F]+);` (lowercase `x` only, all-or-nothing).
    decode_numeric(&s, true)
}

fn decode_numeric(text: &str, hex: bool) -> String {
    let prefix = if hex { "&#x" } else { "&#" };
    if !text.contains(prefix) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        let digits_len = after
            .bytes()
            .take_while(|b| if hex { b.is_ascii_hexdigit() } else { b.is_ascii_digit() })
            .count();
        if digits_len > 0 && after.as_bytes().get(digits_len) == Some(&b';') {
            let digits = &after[..digits_len];
            let Ok(cp) = u32::from_str_radix(digits, if hex { 16 } else { 10 }) else {
                return text.to_string();
            };
            if cp > 0x10_FFFF {
                // Legacy all-or-nothing behavior: leave all refs of this kind untouched.
                return text.to_string();
            }
            // Python `chr()` accepts surrogates 0xD800..=0xDFFF, which are later
            // replaced with `-` by `DISALLOWED_CHARS_PATTERN`.
            let ch = char::from_u32(cp).unwrap_or('-');
            out.push(ch);
            rest = &after[digits_len + 1..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// Turn a display name into an object id following Home Assistant's
/// `homeassistant.util.slugify` (except returning `""` when the result is empty;
/// callers that need HA's `"unknown"` fallback for non-empty input add it).
pub fn slugify(name: &str) -> String {
    // Fast path for plain ASCII without HTML entities or single quotes.
    if name.is_ascii() && !name.contains(['&', '\'']) {
        return finish_ascii(name);
    }
    // 1. Replace runs of `'` with `-`.
    let mut quoted = String::with_capacity(name.len());
    let mut in_quote = false;
    for c in name.chars() {
        if c == '\'' {
            if !in_quote {
                quoted.push('-');
                in_quote = true;
            }
        } else {
            in_quote = false;
            quoted.push(c);
        }
    }
    // 2. NFKD + BMP transliteration.
    let transliterated = transliterate(&quoted);
    // 3. HTML4 + decimal + hex entities.
    let decoded = decode_entities(&transliterated);
    // 4. NFKD + lowercase + drop `'` (introduced by transliteration or entities).
    let mut cleaned = String::with_capacity(decoded.len());
    let push_lower = |out: &mut String, c: char| {
        if c == '\'' {
            return;
        }
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else {
            for lc in c.to_lowercase() {
                if lc != '\'' {
                    out.push(lc);
                }
            }
        }
    };
    if decoded.is_ascii() {
        for c in decoded.chars() {
            push_lower(&mut cleaned, c);
        }
    } else {
        for c in decoded.nfkd() {
            push_lower(&mut cleaned, c);
        }
    }
    finish_ascii(&cleaned)
}

fn finish_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    for (i, c) in text.char_indices() {
        let digit_at = |j: Option<usize>| j.and_then(|j| bytes.get(j)).is_some_and(u8::is_ascii_digit);
        if c == ',' && digit_at(i.checked_sub(1)) && digit_at(Some(i + 1)) {
            continue;
        }
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('_') {
            out.push('_');
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn entity_decoding_and_bmp_transliteration_edge_cases() {
        // Legacy all-or-nothing numeric entity overflow leaves all refs of that kind untouched.
        assert_eq!(slugify("&#65; &#999999999;"), "65_999999999");
        // Lowercase x only for hex entities in legacy pipeline.
        assert_eq!(slugify("&#x41;"), "a");
        assert_eq!(slugify("&#X41;"), "x41");
        // Python `chr()` accepts surrogates 0xD800..=0xDFFF (dropped later), so neighbors still decode.
        assert_eq!(slugify("&#xD800; &#x41;"), "a");
        // Unknown named entity stays literal.
        assert_eq!(slugify("&nosuch;"), "nosuch");
        // Quotes normalized to separator initially, dropped if produced by entities/transliteration.
        assert_eq!(slugify("a'b"), "a_b");
        assert_eq!(slugify("a&#39;b"), "ab");
        // BMP symbols/emoji match HA's `text-unidecode` (stripped, not turned into English names).
        assert_eq!(slugify("⚡ Power"), "power");
        assert_eq!(slugify("☕ Coffee"), "coffee");
        assert_eq!(slugify("✅ OK"), "ok");
        assert_eq!(slugify("₹ Cost"), "cost");
    }

    proptest! {
        /// Any Unicode string (including entities, emoji, accents, quotes) yields
        /// a valid lowercase ASCII object_id (or empty) and is idempotent.
        #[test]
        fn slugify_unicode_is_idempotent_and_ascii(text in "(\\PC|&[a-z]{1,6};|&#[0-9]{1,5};|&#x[0-9a-f]{1,4};){0,16}") {
            let s = slugify(&text);
            prop_assert!(s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
            prop_assert!(!s.starts_with('_') && !s.ends_with('_') && !s.contains("__"));
            prop_assert_eq!(slugify(&s), s);
        }
    }
}
