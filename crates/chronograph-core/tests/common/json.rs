//! Independent reader of known-good W3C manifests and results (SPARQL and JSON-LD).

#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn str(&self) -> &str {
        match self {
            Json::Str(s) => s,
            other => panic!("not a JSON string: {other:?}"),
        }
    }
}

pub fn parse_json(text: &str) -> Json {
    fn ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }
    fn value(s: &str, i: &mut usize) -> Json {
        let b = s.as_bytes();
        ws(b, i);
        match b[*i] {
            b'{' => {
                *i += 1;
                let mut entries = Vec::new();
                ws(b, i);
                if b[*i] == b'}' {
                    *i += 1;
                    return Json::Obj(entries);
                }
                loop {
                    ws(b, i);
                    let Json::Str(k) = value(s, i) else {
                        panic!("key")
                    };
                    ws(b, i);
                    assert_eq!(b[*i], b':');
                    *i += 1;
                    let v = value(s, i);
                    entries.push((k, v));
                    ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b'}');
                        *i += 1;
                        return Json::Obj(entries);
                    }
                }
            }
            b'[' => {
                *i += 1;
                let mut items = Vec::new();
                ws(b, i);
                if b[*i] == b']' {
                    *i += 1;
                    return Json::Arr(items);
                }
                loop {
                    items.push(value(s, i));
                    ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b']');
                        *i += 1;
                        return Json::Arr(items);
                    }
                }
            }
            b'"' => {
                *i += 1;
                let mut out = String::new();
                loop {
                    let c = s[*i..].chars().next().unwrap();
                    *i += c.len_utf8();
                    match c {
                        '"' => return Json::Str(out),
                        '\\' => {
                            let e = b[*i];
                            *i += 1;
                            match e {
                                b'n' => out.push('\n'),
                                b't' => out.push('\t'),
                                b'r' => out.push('\r'),
                                b'b' => out.push('\u{8}'),
                                b'f' => out.push('\u{C}'),
                                b'u' => {
                                    let mut code = u32::from_str_radix(&s[*i..*i + 4], 16).unwrap();
                                    *i += 4;
                                    if (0xD800..0xDC00).contains(&code) {
                                        let low =
                                            u32::from_str_radix(&s[*i + 2..*i + 6], 16).unwrap();
                                        *i += 6;
                                        code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                    }
                                    out.push(char::from_u32(code).unwrap());
                                }
                                other => out.push(other as char),
                            }
                        }
                        c => out.push(c),
                    }
                }
            }
            b't' => {
                *i += 4;
                Json::Bool(true)
            }
            b'f' => {
                *i += 5;
                Json::Bool(false)
            }
            b'n' => {
                *i += 4;
                Json::Null
            }
            _ => {
                let start = *i;
                while *i < b.len()
                    && matches!(b[*i], b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
                {
                    *i += 1;
                }
                Json::Num(s[start..*i].parse().unwrap())
            }
        }
    }
    let mut i = 0;
    let text = text.trim_start_matches('\u{FEFF}');
    let result = value(text, &mut i);
    ws(text.as_bytes(), &mut i);
    assert_eq!(i, text.len(), "trailing JSON input");
    result
}
