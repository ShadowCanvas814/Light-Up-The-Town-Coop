//! Pure-Rust Valve KeyValues (`.vdf` / `.acf`) recursive-descent parser.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Str(String),
    Map(Vec<(String, VdfValue)>),
}

impl VdfValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            VdfValue::Str(s) => Some(s.as_str()),
            VdfValue::Map(_) => None,
        }
    }

    pub fn as_map(&self) -> Option<&[(String, VdfValue)]> {
        match self {
            VdfValue::Map(entries) => Some(entries.as_slice()),
            VdfValue::Str(_) => None,
        }
    }

    /// Case-insensitive child lookup on a map node.
    pub fn get_ci(&self, key: &str) -> Option<&VdfValue> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }
}

const MAX_VDF_DEPTH: usize = 64;

/// Parse a Valve KeyValues document into a root `VdfValue::Map`.
pub fn parse_vdf(input: &str) -> Result<VdfValue, String> {
    let stripped = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser {
        bytes: stripped.as_bytes(),
        pos: 0,
    };
    let entries = parser.parse_map(false, 0)?;
    Ok(VdfValue::Map(entries))
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws_and_comments(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() {
                self.pos += 1;
            } else if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/' {
                self.pos += 2;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
    }

    fn parse_map(
        &mut self,
        expect_close_brace: bool,
        depth: usize,
    ) -> Result<Vec<(String, VdfValue)>, String> {
        if depth > MAX_VDF_DEPTH {
            return Err(format!("VDF nesting depth exceeded {MAX_VDF_DEPTH}"));
        }
        let mut entries = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                if expect_close_brace {
                    return Err("unexpected EOF before '}' in VDF".into());
                }
                break;
            }
            if self.bytes[self.pos] == b'}' {
                if expect_close_brace {
                    self.pos += 1;
                    break;
                }
                return Err(format!("unexpected '}}' at byte {}", self.pos));
            }

            let key = self.parse_token()?;
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                return Err(format!("unexpected EOF after key '{key}'"));
            }

            let value = if self.bytes[self.pos] == b'{' {
                self.pos += 1;
                VdfValue::Map(self.parse_map(true, depth + 1)?)
            } else {
                VdfValue::Str(self.parse_token()?)
            };
            entries.push((key, value));
        }
        Ok(entries)
    }

    fn parse_token(&mut self) -> Result<String, String> {
        self.skip_ws_and_comments();
        if self.pos >= self.bytes.len() {
            return Err("unexpected EOF expecting token".into());
        }
        if self.bytes[self.pos] == b'"' {
            self.parse_quoted()
        } else {
            self.parse_unquoted()
        }
    }

    fn parse_quoted(&mut self) -> Result<String, String> {
        self.pos += 1; // consume opening '"'
        let mut out = Vec::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => {
                    return String::from_utf8(out)
                        .map_err(|e| format!("invalid UTF-8 in VDF string: {e}"));
                }
                b'\\' if self.pos < self.bytes.len() => {
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'\\' => out.push(b'\\'),
                        b'"' => out.push(b'"'),
                        b'n' => out.push(b'\n'),
                        b't' => out.push(b'\t'),
                        b'r' => out.push(b'\r'),
                        other => {
                            out.push(b'\\');
                            out.push(other);
                        }
                    }
                }
                other => out.push(other),
            }
        }
        Err("unterminated quoted string in VDF".into())
    }

    fn parse_unquoted(&mut self) -> Result<String, String> {
        let start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b'{' || b == b'}' || b == b'"' {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return Err(format!("unexpected character at byte {}", self.pos));
        }
        String::from_utf8(self.bytes[start..self.pos].to_vec())
            .map_err(|e| format!("invalid UTF-8 in VDF token: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modern_and_legacy_libraryfolders() {
        let modern = r#"
        // comment line
        "libraryfolders"
        {
            "0"
            {
                "path"      "C:\\Program Files (x86)\\Steam"
                "apps"
                {
                    "3419910"   "10109061046"
                }
            }
            "1"
            {
                "path"      "D:\\Games\\SteamLibrary"
            }
        }
        "#;
        let root = parse_vdf(modern).unwrap();
        let lf = root.get_ci("libraryfolders").unwrap();
        assert_eq!(
            lf.get_ci("0").unwrap().get_ci("path").unwrap().as_str(),
            Some(r"C:\Program Files (x86)\Steam")
        );
        assert_eq!(
            lf.get_ci("1").unwrap().get_ci("path").unwrap().as_str(),
            Some(r"D:\Games\SteamLibrary")
        );

        let legacy = "\u{feff}\"LibraryFolders\"\n{\n\t\"1\"\t\t\"E:\\\\SteamLib\"\n}\n";
        let lroot = parse_vdf(legacy).unwrap();
        assert_eq!(
            lroot.get_ci("libraryfolders").unwrap().get_ci("1").unwrap().as_str(),
            Some(r"E:\SteamLib")
        );
    }

    #[test]
    fn parses_appmanifest_acf() {
        let acf = r#"
        "AppState"
        {
            "appid"         "3419910"
            "name"          "Light Up The Town"
            "installdir"    "Light Up The Town"
            "buildid"       "27239059"
        }
        "#;
        let root = parse_vdf(acf).unwrap();
        let app = root.get_ci("AppState").unwrap();
        assert_eq!(app.get_ci("installdir").unwrap().as_str(), Some("Light Up The Town"));
        assert_eq!(app.get_ci("buildid").unwrap().as_str(), Some("27239059"));
    }

    #[test]
    fn rejects_deeply_nested_vdf_without_stack_overflow() {
        let mut deep = String::new();
        for _ in 0..2_000 {
            deep.push_str("\"a\" { ");
        }
        for _ in 0..2_000 {
            deep.push_str("} ");
        }
        let err = parse_vdf(&deep).expect_err("deep VDF nesting must error cleanly");
        assert!(err.contains("nesting depth"), "unexpected error: {err}");
    }
}
