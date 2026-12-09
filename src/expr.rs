use anyhow::{Result, bail};

/// Parsed boolean filter expression supporting pytest `-k` and `-m` syntax:
/// `or`, `and`, `not`, parentheses, and identifier/substring atoms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FilterExpr {
    Ident(String),
    Not(Box<FilterExpr>),
    And(Box<FilterExpr>, Box<FilterExpr>),
    Or(Box<FilterExpr>, Box<FilterExpr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    And,
    Or,
    Not,
    Ident(String),
}

impl FilterExpr {
    pub fn parse(input: &str) -> Result<Self> {
        let tokens = tokenize(input)?;
        if tokens.is_empty() {
            bail!("empty filter expression");
        }
        let mut parser = Parser { tokens, pos: 0 };
        let expr = parser.parse_or()?;
        if parser.pos < parser.tokens.len() {
            bail!(
                "unexpected token {:?} in expression {:?}",
                parser.tokens[parser.pos],
                input
            );
        }
        Ok(expr)
    }

    /// Evaluate as a pytest `-m` (marker) expression: exact match on marker names.
    pub fn eval_markers(&self, markers: &[String]) -> bool {
        self.eval(&|ident| markers.iter().any(|m| m == ident))
    }

    /// Evaluate as a pytest `-k` (keyword) expression: case-insensitive substring match
    /// against nodeid or any keyword (file, class, function, marker names).
    pub fn eval_keywords(&self, haystack_lower: &str, markers_lower: &[String]) -> bool {
        self.eval(&|ident| {
            let needle = ident.to_ascii_lowercase();
            haystack_lower.contains(&needle) || markers_lower.iter().any(|m| m.contains(&needle))
        })
    }

    pub fn eval(&self, matcher: &dyn Fn(&str) -> bool) -> bool {
        match self {
            FilterExpr::Ident(s) => matcher(s),
            FilterExpr::Not(inner) => !inner.eval(matcher),
            FilterExpr::And(l, r) => l.eval(matcher) && r.eval(matcher),
            FilterExpr::Or(l, r) => l.eval(matcher) || r.eval(matcher),
        }
    }

    /// Returns true if the expression contains any `not` operator.
    /// Useful for knowing whether additional dynamically-attached markers could flip a false result to true.
    pub fn has_negation(&self) -> bool {
        match self {
            FilterExpr::Ident(_) => false,
            FilterExpr::Not(_) => true,
            FilterExpr::And(l, r) | FilterExpr::Or(l, r) => l.has_negation() || r.has_negation(),
        }
    }
}

fn tokenize(input: &str) -> Result<Vec<Token>> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(Token::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                i += 1;
            }
            '"' | '\'' => {
                let quote = ch;
                i += 1;
                let mut buf = String::new();
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    buf.push(chars[i]);
                    i += 1;
                }
                if i >= chars.len() {
                    bail!("unterminated string literal in expression {:?}", input);
                }
                i += 1; // closing quote
                tokens.push(Token::Ident(buf));
            }
            _ => {
                let mut buf = String::new();
                while i < chars.len()
                    && !chars[i].is_whitespace()
                    && chars[i] != '('
                    && chars[i] != ')'
                {
                    buf.push(chars[i]);
                    i += 1;
                }
                match buf.as_str() {
                    "and" => tokens.push(Token::And),
                    "or" => tokens.push(Token::Or),
                    "not" => tokens.push(Token::Not),
                    _ => tokens.push(Token::Ident(buf)),
                }
            }
        }
    }

    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn next(&mut self) -> Option<Token> {
        if self.pos < self.tokens.len() {
            let t = self.tokens[self.pos].clone();
            self.pos += 1;
            Some(t)
        } else {
            None
        }
    }

    fn parse_or(&mut self) -> Result<FilterExpr> {
        let mut left = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Or)) {
            self.next();
            let right = self.parse_and()?;
            left = FilterExpr::Or(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<FilterExpr> {
        let mut left = self.parse_not()?;
        while matches!(self.peek(), Some(Token::And)) {
            self.next();
            let right = self.parse_not()?;
            left = FilterExpr::And(Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn parse_not(&mut self) -> Result<FilterExpr> {
        if matches!(self.peek(), Some(Token::Not)) {
            self.next();
            let inner = self.parse_not()?;
            Ok(FilterExpr::Not(Box::new(inner)))
        } else {
            self.parse_atom()
        }
    }

    fn parse_atom(&mut self) -> Result<FilterExpr> {
        match self.next() {
            Some(Token::LParen) => {
                let expr = self.parse_or()?;
                match self.next() {
                    Some(Token::RParen) => Ok(expr),
                    other => bail!("expected ')', got {:?}", other),
                }
            }
            Some(Token::Ident(s)) => Ok(FilterExpr::Ident(s)),
            other => bail!("unexpected token in expression: {:?}", other),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_marker_expressions() {
        let e = FilterExpr::parse("slow and not integration").unwrap();
        assert!(e.eval_markers(&["slow".into()]));
        assert!(!e.eval_markers(&["slow".into(), "integration".into()]));
        assert!(!e.eval_markers(&["fast".into()]));

        let e2 = FilterExpr::parse("(db or network) and not flaky").unwrap();
        assert!(e2.eval_markers(&["network".into()]));
        assert!(!e2.eval_markers(&["network".into(), "flaky".into()]));
    }

    #[test]
    fn evaluates_keyword_expressions() {
        let e = FilterExpr::parse("math and not divide").unwrap();
        assert!(e.eval_keywords("tests/test_math.py::test_add", &[]));
        assert!(!e.eval_keywords("tests/test_math.py::test_divide", &[]));

        let e2 = FilterExpr::parse("test_foo[1-2]").unwrap();
        assert!(e2.eval_keywords("tests/test_x.py::test_foo[1-2]", &[]));
    }
}
