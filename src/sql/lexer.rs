#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    /// Identifier or keyword, as written. Keywords are matched case-insensitively.
    Word(String),
    /// "quoted identifier": never a keyword.
    Quoted(String),
    Int(i64),
    Str(String),
    Sym(&'static str),
}

const SYMBOLS: [&str; 18] = [
    "<=", ">=", "!=", "<>", "==", "||", "(", ")", ",", ";", "*", "+", "-", "/", "%", "=", "<", ">",
];

pub fn lex(src: &str) -> Result<Vec<(Tok, usize)>, String> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let start = i;
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c == b'-' && b.get(i + 1) == Some(&b'-') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if c.is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b'.') {
                return Err(format!("unsupported number near \"{}\"", &src[start..=i]));
            }
            let n = src[start..i]
                .parse::<i64>()
                .map_err(|_| format!("integer too large: {}", &src[start..i]))?;
            out.push((Tok::Int(n), start));
        } else if c.is_ascii_alphabetic() || c == b'_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push((Tok::Word(src[start..i].to_string()), start));
        } else if c == b'\'' || c == b'"' {
            // Quotes are escaped by doubling them, as in SQL.
            let q = c;
            let mut s = String::new();
            i += 1;
            loop {
                let Some(ch) = src[i..].chars().next() else {
                    return Err("unterminated string".into());
                };
                if ch as u32 == q as u32 {
                    if b.get(i + 1) == Some(&q) {
                        s.push(ch);
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                s.push(ch);
                i += ch.len_utf8();
            }
            out.push((if q == b'\'' { Tok::Str(s) } else { Tok::Quoted(s) }, start));
        } else if c == b'.' {
            out.push((Tok::Sym("."), start));
            i += 1;
        } else if let Some(sym) = SYMBOLS.iter().find(|s| src[i..].starts_with(**s)) {
            out.push((Tok::Sym(sym), start));
            i += sym.len();
        } else {
            let ch = src[i..].chars().next().unwrap();
            return Err(format!("unexpected character '{ch}'"));
        }
    }
    Ok(out)
}
