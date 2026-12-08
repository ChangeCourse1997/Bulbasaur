//! Inline calculator: "12*1.08", "=2^10", "sqrt(2)", "200*15%".

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Op(char),
    LParen,
    RParen,
    Ident(String),
}

fn lex(s: &str) -> Option<Vec<Tok>> {
    let cs: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        match c {
            ' ' | '\t' => i += 1,
            '0'..='9' | '.' => {
                let mut t = String::new();
                while i < cs.len() && (cs[i].is_ascii_digit() || cs[i] == '.' || cs[i] == ',' || cs[i] == '_') {
                    if cs[i] != ',' && cs[i] != '_' {
                        t.push(cs[i]);
                    }
                    i += 1;
                }
                // Exponent: 1e6, 2.5e-3
                if i + 1 < cs.len() && (cs[i] == 'e' || cs[i] == 'E') {
                    let mut j = i + 1;
                    if j < cs.len() && (cs[j] == '+' || cs[j] == '-') {
                        j += 1;
                    }
                    if j < cs.len() && cs[j].is_ascii_digit() {
                        t.push('e');
                        t.extend(&cs[i + 1..j]);
                        i = j;
                        while i < cs.len() && cs[i].is_ascii_digit() {
                            t.push(cs[i]);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Num(t.parse().ok()?));
            }
            '+' | '-' | '/' | '^' | '%' => {
                out.push(Tok::Op(c));
                i += 1;
            }
            '*' => {
                if cs.get(i + 1) == Some(&'*') {
                    out.push(Tok::Op('^'));
                    i += 2;
                } else {
                    out.push(Tok::Op('*'));
                    i += 1;
                }
            }
            '×' => {
                out.push(Tok::Op('*'));
                i += 1;
            }
            '÷' => {
                out.push(Tok::Op('/'));
                i += 1;
            }
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            c if c.is_ascii_alphabetic() => {
                let mut t = String::new();
                while i < cs.len() && cs[i].is_ascii_alphanumeric() {
                    t.push(cs[i].to_ascii_lowercase());
                    i += 1;
                }
                if t == "x" {
                    out.push(Tok::Op('*'));
                } else {
                    out.push(Tok::Ident(t));
                }
            }
            _ => return None,
        }
    }
    Some(out)
}

struct P {
    t: Vec<Tok>,
    i: usize,
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    fn eat_op(&mut self, ops: &[char]) -> Option<char> {
        if let Some(Tok::Op(c)) = self.peek() {
            if ops.contains(c) {
                let c = *c;
                self.i += 1;
                return Some(c);
            }
        }
        None
    }

    // expr := term (('+'|'-') term)*
    fn expr(&mut self) -> Option<f64> {
        let mut v = self.term()?;
        while let Some(op) = self.eat_op(&['+', '-']) {
            let r = self.term()?;
            v = if op == '+' { v + r } else { v - r };
        }
        Some(v)
    }

    // term := unary (('*'|'/') unary)*
    fn term(&mut self) -> Option<f64> {
        let mut v = self.unary()?;
        while let Some(op) = self.eat_op(&['*', '/']) {
            let r = self.unary()?;
            v = if op == '*' { v * r } else { v / r };
        }
        Some(v)
    }

    // unary := ('-'|'+') unary | power
    fn unary(&mut self) -> Option<f64> {
        match self.eat_op(&['-', '+']) {
            Some('-') => Some(-self.unary()?),
            Some(_) => self.unary(),
            None => self.power(),
        }
    }

    // power := postfix ('^' unary)?    (right-associative, binds tighter than unary minus)
    fn power(&mut self) -> Option<f64> {
        let b = self.postfix()?;
        if self.eat_op(&['^']).is_some() {
            let e = self.unary()?;
            return Some(b.powf(e));
        }
        Some(b)
    }

    // postfix := primary '%'*
    fn postfix(&mut self) -> Option<f64> {
        let mut v = self.primary()?;
        while self.eat_op(&['%']).is_some() {
            v /= 100.0;
        }
        Some(v)
    }

    fn primary(&mut self) -> Option<f64> {
        match self.peek()?.clone() {
            Tok::Num(n) => {
                self.i += 1;
                Some(n)
            }
            Tok::LParen => {
                self.i += 1;
                let v = self.expr()?;
                // Tolerate a missing closing paren at the end while typing.
                if self.peek() == Some(&Tok::RParen) {
                    self.i += 1;
                } else if self.peek().is_some() {
                    return None;
                }
                Some(v)
            }
            Tok::Ident(name) => {
                self.i += 1;
                match name.as_str() {
                    "pi" => return Some(std::f64::consts::PI),
                    "e" => return Some(std::f64::consts::E),
                    "tau" => return Some(std::f64::consts::TAU),
                    _ => {}
                }
                let f: fn(f64) -> f64 = match name.as_str() {
                    "sqrt" => f64::sqrt,
                    "cbrt" => f64::cbrt,
                    "abs" => f64::abs,
                    "round" => f64::round,
                    "floor" => f64::floor,
                    "ceil" => f64::ceil,
                    "ln" => f64::ln,
                    "log" => f64::log10,
                    "log2" => f64::log2,
                    "exp" => f64::exp,
                    "sin" => |x: f64| x.to_radians().sin(),
                    "cos" => |x: f64| x.to_radians().cos(),
                    "tan" => |x: f64| x.to_radians().tan(),
                    _ => return None,
                };
                let arg = self.power()?;
                Some(f(arg))
            }
            _ => None,
        }
    }
}

/// Evaluate `q` if it looks like arithmetic. Returns (display, plain) strings.
pub fn eval(q: &str) -> Option<(String, String)> {
    let q = q.trim();
    let (forced, body) = match q.strip_prefix('=') {
        Some(rest) => (true, rest.trim()),
        None => (false, q),
    };
    if body.is_empty() {
        return None;
    }
    let toks = lex(body)?;
    let has_num = toks.iter().any(|t| matches!(t, Tok::Num(_)) || matches!(t, Tok::Ident(n) if n == "pi" || n == "tau"));
    let has_op = toks.iter().any(|t| matches!(t, Tok::Op(_) | Tok::LParen));
    if !forced {
        if !has_num || !has_op {
            return None;
        }
        // "2024-05", "12-3-2024": look like dates/file names, not sums.
        if !body.contains(' ') && body.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return None;
        }
        // A lone word ("e", "pi", "log") is a search, not a sum.
        if toks.len() == 1 {
            return None;
        }
    }
    let mut p = P { t: toks, i: 0 };
    let v = p.expr()?;
    if p.i != p.t.len() || !v.is_finite() {
        return None;
    }
    Some((group(&plain(v)), plain(v)))
}

fn plain(v: f64) -> String {
    let v = if v == 0.0 { 0.0 } else { v }; // no "-0"
    if v.fract() == 0.0 && v.abs() < 1e15 {
        return format!("{}", v as i64);
    }
    if v.abs() >= 1e15 || v.abs() < 1e-9 {
        return format!("{v:e}");
    }
    let s = format!("{v:.10}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Thousands separators for display: 1234567.5 -> 1,234,567.5
fn group(s: &str) -> String {
    if s.contains('e') {
        return s.to_string();
    }
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (int, frac) = match s.find('.') {
        Some(p) => (&s[..p], &s[p..]),
        None => (s, ""),
    };
    let mut out = String::new();
    for (k, c) in int.chars().enumerate() {
        if k > 0 && (int.len() - k) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    format!("{}{out}{frac}", if neg { "-" } else { "" })
}

#[cfg(test)]
mod tests {
    use super::eval;

    fn v(q: &str) -> Option<String> {
        eval(q).map(|r| r.1)
    }

    #[test]
    fn arithmetic() {
        assert_eq!(v("1+2*3").as_deref(), Some("7"));
        assert_eq!(v("(1+2)*3").as_deref(), Some("9"));
        assert_eq!(v("2^10").as_deref(), Some("1024"));
        assert_eq!(v("-2^2").as_deref(), Some("-4"));
        assert_eq!(v("2**3").as_deref(), Some("8"));
        assert_eq!(v("10/4").as_deref(), Some("2.5"));
        assert_eq!(v("200*15%").as_deref(), Some("30"));
        assert_eq!(v("3 x 4").as_deref(), Some("12"));
        assert_eq!(v("1,000*3").as_deref(), Some("3000"));
        assert_eq!(v("sqrt 16 + 1").as_deref(), Some("5"));
        assert_eq!(v("=sqrt 2").as_deref(), Some("1.4142135624"));
        assert_eq!(v("sqrt(2)").as_deref(), Some("1.4142135624"));
        assert_eq!(v("=42").as_deref(), Some("42"));
        assert_eq!(v("0.1+0.2").as_deref(), Some("0.3"));
        assert_eq!(v("(1+2").as_deref(), Some("3"));
        assert_eq!(eval("1234567*1").unwrap().0, "1,234,567");
    }

    #[test]
    fn not_math() {
        for q in ["resume", "42", "2024-05", "12-3-2024", "e", "pi", "log", "report q3", "1/0", "x", "c++", "a+b", "log 2024", "sqrt 2"] {
            assert_eq!(v(q), None, "{q}");
        }
    }
}
