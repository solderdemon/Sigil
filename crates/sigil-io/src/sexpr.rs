//! Minimal S-expression reader shared by Specctra DSN/SES and (later) `.kicad_pcb`.
//!
//! Quirk handled: Specctra's `(string_quote ")` declares the quote character with a bare,
//! unbalanced quote, so the token after `string_quote` is read as a single raw character.

use crate::IoError;

#[derive(Debug, Clone, PartialEq)]
pub enum Sexpr {
    Atom(String),
    List(Vec<Sexpr>),
}

impl Sexpr {
    pub fn as_atom(&self) -> Option<&str> {
        match self {
            Sexpr::Atom(s) => Some(s),
            Sexpr::List(_) => None,
        }
    }

    pub fn items(&self) -> &[Sexpr] {
        match self {
            Sexpr::List(v) => v,
            Sexpr::Atom(_) => &[],
        }
    }

    /// First atom of a list: `(net ...)` → `"net"`.
    pub fn head(&self) -> Option<&str> {
        self.items().first().and_then(Sexpr::as_atom)
    }

    /// Everything after the head.
    pub fn args(&self) -> &[Sexpr] {
        self.items().get(1..).unwrap_or(&[])
    }

    /// Leading atoms after the head, up to the first sub-list.
    pub fn atoms(&self) -> impl Iterator<Item = &str> {
        self.args().iter().map_while(Sexpr::as_atom)
    }

    /// The `i`-th argument as an atom.
    pub fn atom(&self, i: usize) -> Option<&str> {
        self.args().get(i).and_then(Sexpr::as_atom)
    }

    /// Direct child lists named `name`.
    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Sexpr> + 'a {
        self.args().iter().filter(move |c| c.head() == Some(name))
    }

    pub fn child(&self, name: &str) -> Option<&Sexpr> {
        self.args().iter().find(|c| c.head() == Some(name))
    }
}

pub fn parse(src: &str) -> Result<Sexpr, IoError> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
        line: 1,
        col: 1,
        quote: b'"',
    };
    p.skip_ws();
    let v = p.list()?;
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    line: usize,
    col: usize,
    quote: u8,
}

impl Parser<'_> {
    fn err(&self, msg: impl Into<String>) -> IoError {
        IoError::Parse {
            line: self.line,
            col: self.col,
            msg: msg.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        if c == b'\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_ascii_whitespace()) {
            self.bump();
        }
    }

    fn list(&mut self) -> Result<Sexpr, IoError> {
        if self.bump() != Some(b'(') {
            return Err(self.err("expected '('"));
        }
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None => return Err(self.err("unexpected end of input")),
                Some(b')') => {
                    self.bump();
                    return Ok(Sexpr::List(items));
                }
                Some(b'(') => items.push(self.list()?),
                Some(_) => {
                    let raw_char = items.len() == 1 && items[0].as_atom() == Some("string_quote");
                    let atom = if raw_char {
                        let c = self.bump().unwrap();
                        self.quote = c;
                        (c as char).to_string()
                    } else {
                        self.atom()?
                    };
                    items.push(Sexpr::Atom(atom));
                }
            }
        }
    }

    /// One token. A quoted part may be followed by more of the same token: KiCad writes pin 3
    /// of a component `J3-X1` as `"J3-X1"-3`, and either side of the `-` may be quoted.
    fn atom(&mut self) -> Result<String, IoError> {
        let mut out = Vec::new();
        while let Some(c) = self.peek() {
            if c == self.quote && matches!(out.last(), None | Some(b'-')) {
                self.bump();
                loop {
                    match self.peek() {
                        None => return Err(self.err("unterminated string")),
                        Some(b) if b == self.quote => {
                            self.bump();
                            break;
                        }
                        Some(b'\\') => {
                            self.bump();
                            match self.peek() {
                                Some(esc) if esc == self.quote || esc == b'\\' => {
                                    out.push(esc);
                                    self.bump();
                                }
                                Some(b'n') => {
                                    out.push(b'\n');
                                    self.bump();
                                }
                                Some(b't') => {
                                    out.push(b'\t');
                                    self.bump();
                                }
                                Some(_) => out.push(b'\\'),
                                None => return Err(self.err("unterminated string")),
                            }
                        }
                        Some(b) => {
                            out.push(b);
                            self.bump();
                        }
                    }
                }
            } else if c.is_ascii_whitespace() || c == b'(' || c == b')' {
                break;
            } else {
                out.push(c);
                self.bump();
            }
        }
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specctra_string_quote_quirk() {
        let src = r#"(pcb "a b" (parser (string_quote ") (x 1)) (net "unconnected-(J1-Pad4)" (pins J1-4)))"#;
        let t = parse(src).unwrap();
        assert_eq!(t.atom(0), Some("a b"));
        let parser = t.child("parser").unwrap();
        assert_eq!(parser.child("string_quote").unwrap().atom(0), Some("\""));
        let net = t.child("net").unwrap();
        assert_eq!(net.atom(0), Some("unconnected-(J1-Pad4)"));
        assert_eq!(
            net.child("pins").unwrap().atoms().collect::<Vec<_>>(),
            ["J1-4"]
        );
    }
    #[test]
    fn quoted_component_with_a_pin_is_one_token() {
        let t = parse(r#"(pins "J3-X1"-3 "a b"-"c 1" J1-"x y" "" 5" "U 1")"#).unwrap();
        assert_eq!(
            t.atoms().collect::<Vec<_>>(),
            ["J3-X1-3", "a b-c 1", "J1-x y", "", "5\"", "U 1"]
        );
    }

    #[test]
    fn escaped_quotes_in_kicad_strings() {
        let t = parse(r#"(property "Value" "10\" cable\\a\nb")"#).unwrap();
        assert_eq!(t.atoms().collect::<Vec<_>>(), ["Value", "10\" cable\\a\nb"]);
    }
}
