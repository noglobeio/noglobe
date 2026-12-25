//! Wildcard patterns (`*` = any run, `?` = one char) with `${...}`
//! variables. Variable values are inserted as literals, so a user name
//! containing `*` can never widen a pattern.

/// One pattern element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    Lit(char),
    Star,
    One,
}

/// Variables a pattern may reference (lower case, without `${}`).
pub const VARIABLES: &[&str] = &["aws:username"];

/// Validate the variables in `pattern` (used when a policy is saved).
pub fn check_variables(pattern: &str) -> Result<(), String> {
    let mut rest = pattern;
    while let Some(i) = rest.find("${") {
        let after = &rest[i + 2..];
        let Some(end) = after.find('}') else {
            return Err(format!("unterminated variable in {pattern:?}"));
        };
        let name = &after[..end];
        if !matches!(name, "*" | "?" | "$")
            && !VARIABLES.contains(&name.to_ascii_lowercase().as_str())
        {
            return Err(format!("unknown policy variable ${{{name}}}"));
        }
        rest = &after[end + 1..];
    }
    Ok(())
}

/// Compile `pattern`, resolving variables through `var`. Returns `None` if a
/// referenced variable has no value (the pattern then matches nothing).
pub fn compile(pattern: &str, var: &dyn Fn(&str) -> Option<String>) -> Option<Vec<Tok>> {
    let mut out = Vec::with_capacity(pattern.len());
    let mut chars = pattern.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c == '$' && pattern[i..].starts_with("${") {
            let end = pattern[i + 2..].find('}')? + i + 2;
            let name = &pattern[i + 2..end];
            match name {
                "*" => out.push(Tok::Lit('*')),
                "?" => out.push(Tok::Lit('?')),
                "$" => out.push(Tok::Lit('$')),
                _ => out.extend(var(&name.to_ascii_lowercase())?.chars().map(Tok::Lit)),
            }
            while chars.peek().is_some_and(|(j, _)| *j <= end) {
                chars.next();
            }
            continue;
        }
        out.push(match c {
            '*' => Tok::Star,
            '?' => Tok::One,
            c => Tok::Lit(c),
        });
    }
    Some(out)
}

/// Match `text` against compiled tokens. Linear-time two-pointer algorithm
/// with single backtrack point (no exponential blow-up).
#[must_use]
pub fn matches(pat: &[Tok], text: &str, ignore_case: bool) -> bool {
    let t: Vec<char> = text.chars().collect();
    let eq = |a: char, b: char| {
        if ignore_case {
            a.to_lowercase().eq(b.to_lowercase())
        } else {
            a == b
        }
    };
    let (mut p, mut s) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while s < t.len() {
        match pat.get(p) {
            Some(Tok::Star) => {
                star = Some((p, s));
                p += 1;
            }
            Some(Tok::One) => {
                p += 1;
                s += 1;
            }
            Some(Tok::Lit(c)) if eq(*c, t[s]) => {
                p += 1;
                s += 1;
            }
            _ => match star {
                Some((sp, ss)) => {
                    p = sp + 1;
                    s = ss + 1;
                    star = Some((sp, ss + 1));
                }
                None => return false,
            },
        }
    }
    pat[p..].iter().all(|t| *t == Tok::Star)
}

/// Convenience: compile without variables and match.
#[must_use]
pub fn simple_match(pattern: &str, text: &str, ignore_case: bool) -> bool {
    compile(pattern, &|_| None).is_some_and(|p| matches(&p, text, ignore_case))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards() {
        assert!(simple_match("*", "", false));
        assert!(simple_match("a*c", "abbbc", false));
        assert!(simple_match("a?c", "abc", false));
        assert!(!simple_match("a?c", "ac", false));
        assert!(simple_match(
            "arn:noglobe:s3:::b/*",
            "arn:noglobe:s3:::b/x/y",
            false
        ));
        assert!(!simple_match(
            "arn:noglobe:s3:::b/*",
            "arn:noglobe:s3:::bb",
            false
        ));
        assert!(simple_match("s3:get*", "s3:GetObject", true));
        assert!(!simple_match("s3:get*", "s3:GetObject", false));
        assert!(simple_match("*a*a*a*a*b", "aaaaaaaaaaaaaaaaaaaaab", false));
        assert!(!simple_match("*a*a*a*a*b", "aaaaaaaaaaaaaaaaaaaaaa", false));
    }

    #[test]
    fn variables_are_literal() {
        let var = |n: &str| (n == "aws:username").then(|| "a*".to_string());
        let p = compile("home/${aws:username}/*", &var).unwrap();
        assert!(matches(&p, "home/a*/x", false));
        assert!(
            !matches(&p, "home/abc/x", false),
            "variable value must not act as wildcard"
        );
        let esc = compile("x${*}", &var).unwrap();
        assert!(matches(&esc, "x*", false));
        assert!(!matches(&esc, "xy", false));
        assert!(compile("${aws:username}", &|_| None).is_none());
        assert!(check_variables("a/${aws:username}/${*}").is_ok());
        assert!(check_variables("a/${aws:userid}").is_err());
        assert!(check_variables("a/${aws:username").is_err());
    }
}
