//! `--prefer` and `--ignore`: which of the paths that share data should represent it.

use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

/// A set of bytes, one bit for each.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ByteSet([u64; 4]);

impl ByteSet {
    const EMPTY: ByteSet = ByteSet([0; 4]);

    fn insert(&mut self, byte: u8) {
        self.0[usize::from(byte / 64)] |= 1 << (byte % 64);
    }

    fn contains(&self, byte: u8) -> bool {
        self.0[usize::from(byte / 64)] >> (byte % 64) & 1 != 0
    }

    fn union(self, other: ByteSet) -> ByteSet {
        ByteSet(std::array::from_fn(|i| self.0[i] | other.0[i]))
    }

    fn complement(self) -> ByteSet {
        ByteSet(self.0.map(|word| !word))
    }

    fn single(byte: u8) -> ByteSet {
        let mut set = ByteSet::EMPTY;
        set.insert(byte);
        set
    }

    fn len(&self) -> u32 {
        self.0.iter().map(|word| word.count_ones()).sum()
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// One byte of the set.
    Byte(ByteSet),
    /// Any bytes, also none.
    Star,
    /// Any one of these.
    Alternatives(Vec<Vec<Token>>),
}

/// The part of a pattern between two slashes.
///
/// `*` stands for any bytes, `?` for one byte, `[a-z]` and `[!a-z]` for a byte in or outside of a
/// set, which can also contain classes such as `[:digit:]`, and `{a,b}` for either alternative.
/// After a backslash, all of these stand for themselves.
#[derive(Clone, Debug, PartialEq)]
struct Glob(Vec<Token>);

impl Glob {
    /// A pattern that matches only `name`.
    fn literal(name: &[u8]) -> Glob {
        Glob(name.iter().map(|&byte| Token::Byte(ByteSet::single(byte))).collect())
    }

    fn parse(pattern: &[u8]) -> Glob {
        let mut tokens = Vec::new();
        let mut rest = pattern;
        while let Some((&byte, after)) = rest.split_first() {
            let itself = (Token::Byte(ByteSet::single(byte)), after);
            let (token, after) = match (byte, after) {
                (b'\\', [escaped, after @ ..]) => (Token::Byte(ByteSet::single(*escaped)), after),
                (b'*',  _)                      => (Token::Star, after),
                (b'?',  _)                      => (Token::Byte(ByteSet::EMPTY.complement()), after),
                (b'[',  _)                      => parse_set(after).unwrap_or(itself),
                (b'{',  _)                      => parse_alternatives(after).unwrap_or(itself),
                _                               => itself,
            };
            // Several stars in a row mean the same as one, and would take longer to match
            if token != Token::Star || tokens.last() != Some(&Token::Star) {
                tokens.push(token);
            }
            rest = after;
        }
        Glob(tokens)
    }

    /// Whether all of `name` matches.
    fn matches(&self, name: &[u8]) -> bool {
        matches_tokens(&self.0, name, &|rest| rest.is_empty())
    }

    /// Whether this can match only one name.
    fn is_literal(&self) -> bool {
        self.0.iter().all(|token| matches!(token, Token::Byte(set) if set.len() == 1))
    }
}

/// Whether some way to match `tokens` with the start of `name` leaves a rest that `accept` accepts.
fn matches_tokens(tokens: &[Token], name: &[u8], accept: &dyn Fn(&[u8]) -> bool) -> bool {
    let Some((token, later)) = tokens.split_first() else {
        return accept(name);
    };
    match token {
        Token::Byte(set) => {
            name.split_first().is_some_and(|(&byte, rest)| set.contains(byte) && matches_tokens(later, rest, accept))
        }
        Token::Star => (0..=name.len()).any(|skipped| matches_tokens(later, &name[skipped..], accept)),
        Token::Alternatives(alternatives) => alternatives.iter().any(|alternative| {
            matches_tokens(alternative, name, &|rest| matches_tokens(later, rest, accept))
        }),
    }
}

/// Parses a set such as `[a-z]`.
///
/// `text` starts after the opening bracket. Returns the set and what follows the closing bracket,
/// or None if there isn't one.
fn parse_set(text: &[u8]) -> Option<(Token, &[u8])> {
    let (negated, text) = match text.strip_prefix(b"!") {
        Some(rest) => (true, rest),
        None       => (false, text),
    };
    let mut set = ByteSet::EMPTY;
    let mut rest = text;
    loop {
        if let Some((class, after)) = rest.strip_prefix(b"[:").and_then(parse_class) {
            set = set.union(class);
            rest = after;
            continue;
        }
        rest = match rest {
            // A bracket at the start belongs to the set
            [b']', after @ ..] if rest.len() < text.len() => {
                return Some((Token::Byte(if negated { set.complement() } else { set }), after));
            }
            [b'\\', escaped, after @ ..] => {
                set.insert(*escaped);
                after
            }
            [first, b'-', last, after @ ..] if *last != b']' => {
                (*first..=*last).for_each(|byte| set.insert(byte));
                // A backslash that ends a range also escapes the next byte
                if *last == b'\\' { &rest[2..] } else { after }
            }
            [byte, after @ ..] => {
                set.insert(*byte);
                after
            }
            [] => return None,
        };
    }
}

/// Parses the name of a class of characters.
///
/// `text` starts after the `[:`. Returns the bytes in the class and what follows the `:]`, or None
/// if there isn't such a class.
fn parse_class(text: &[u8]) -> Option<(ByteSet, &[u8])> {
    let length = text.windows(2).position(|pair| pair == b":]")?;
    let contains: fn(&u8) -> bool = match &text[..length] {
        b"alnum"  => u8::is_ascii_alphanumeric,
        b"alpha"  => u8::is_ascii_alphabetic,
        b"blank"  => |byte| matches!(byte, b' ' | b'\t'),
        b"cntrl"  => u8::is_ascii_control,
        b"digit"  => u8::is_ascii_digit,
        b"graph"  => u8::is_ascii_graphic,
        b"lower"  => u8::is_ascii_lowercase,
        b"print"  => |byte| matches!(byte, b' '..=b'~'),
        b"punct"  => u8::is_ascii_punctuation,
        b"space"  => |byte| matches!(byte, b' ' | b'\t'..=b'\r'),
        b"upper"  => u8::is_ascii_uppercase,
        b"xdigit" => u8::is_ascii_hexdigit,
        _         => return None,
    };
    let mut set = ByteSet::EMPTY;
    (0..128).filter(contains).for_each(|byte| set.insert(byte));
    Some((set, &text[length + 2..]))
}

/// Parses alternatives such as `{a,b}`.
///
/// `text` starts after the opening brace. Returns the alternatives and what follows the closing
/// brace, or None if there isn't one.
fn parse_alternatives(text: &[u8]) -> Option<(Token, &[u8])> {
    let mut alternatives = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    let mut position = 0;
    loop {
        match text.get(position)? {
            b'\\' => position += 1,
            b'{'  => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            end @ (b',' | b'}') if depth == 0 => {
                alternatives.push(Glob::parse(&text[start..position]).0);
                start = position + 1;
                if *end == b'}' {
                    return Some((Token::Alternatives(alternatives), &text[start..]));
                }
            }
            _ => {}
        }
        position += 1;
    }
}

/// Removes `.`, repeated slashes, and `..` with the name before it from a path, without looking at
/// the filesystem. Returns `.` if nothing is left.
pub fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir if matches!(result.components().next_back(), Some(Component::Normal(_))) => {
                result.pop();
            }
            Component::ParentDir if result.is_absolute() => {}
            other => result.push(other),
        }
    }
    if result.as_os_str().is_empty() {
        result.push(".");
    }
    result
}

#[derive(Clone, Debug, PartialEq)]
enum Part {
    /// `**`: any number of names, also none.
    AnyNames,
    /// One name.
    Name(Glob),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RuleKind {
    Prefer,
    Ignore,
}

/// Which paths to prefer or to ignore when choosing a representative.
#[derive(Clone, Debug, PartialEq)]
pub struct PathRule {
    pub kind: RuleKind,
    /// From the root of the filesystem downwards.
    parts: Vec<Part>,
}

impl PathRule {
    /// A rule for `names`, from the root of the filesystem downwards, and for everything below.
    pub fn exact<'a>(kind: RuleKind, names: impl IntoIterator<Item = &'a [u8]>) -> PathRule {
        PathRule { kind, parts: names.into_iter().map(|name| Part::Name(Glob::literal(name))).collect() }
    }

    /// Parses the value of `--prefer` or `--ignore`.
    ///
    /// `fs_path` is the path to the root of the filesystem. Fails if `pattern` is empty, or if it
    /// is relative to the current directory and that is unknown.
    pub fn parse(kind: RuleKind, pattern: &OsStr, fs_path: &Path) -> io::Result<PathRule> {
        let pattern = normalize(&std::path::absolute(pattern)?);
        let fs_path = normalize(&std::path::absolute(fs_path)?);
        let relative = pattern.strip_prefix(&fs_path).unwrap_or_else(|_| {
            eprintln!(
                "Warning: --prefer/--ignore path '{}' does not start with '{}', assuming you meant '{}{}'",
                pattern.display(), fs_path.display(), fs_path.display(), pattern.display(),
            );
            pattern.strip_prefix("/").expect("the path is absolute")
        });
        let parts = relative.iter().map(|name| match name.as_bytes() {
            b"**" => Part::AnyNames,
            name  => Part::Name(Glob::parse(name)),
        });
        Ok(PathRule { kind, parts: parts.collect() })
    }

    /// Whether this rule is about a path, or about a directory that contains it.
    ///
    /// `names` are the names in the path, from the root of the filesystem downwards.
    pub fn matches(&self, names: &[&[u8]]) -> bool {
        fn matches_parts(parts: &[Part], names: &[&[u8]]) -> bool {
            let Some((part, later)) = parts.split_first() else {
                return true;
            };
            match part {
                Part::AnyNames   => (0..=names.len()).any(|skipped| matches_parts(later, &names[skipped..])),
                Part::Name(glob) => {
                    names.split_first().is_some_and(|(name, rest)| glob.matches(name) && matches_parts(later, rest))
                }
            }
        }
        matches_parts(&self.parts, names)
    }

    /// Whether this rule is about exactly this path and what is below it, without wildcards.
    ///
    /// `names` are the names in the path, from the root of the filesystem downwards.
    pub fn is_exactly(&self, names: &[&[u8]]) -> bool {
        self.parts.len() == names.len()
            && self.parts.iter().zip(names).all(|(part, name)| {
                matches!(part, Part::Name(glob) if glob.is_literal() && glob.matches(name))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glob_matches(name: &str, pattern: &str) -> bool {
        Glob::parse(pattern.as_bytes()).matches(name.as_bytes())
    }

    /// Checks names that a pattern should and shouldn't match, each separated by spaces.
    fn check(pattern: &str, matching: &str, other: &str) {
        for name in matching.split_whitespace() {
            assert!(glob_matches(name, pattern), "{pattern} should match {name}");
        }
        for name in other.split_whitespace() {
            assert!(!glob_matches(name, pattern), "{pattern} should not match {name}");
        }
    }

    #[test]
    fn wildcards() {
        check("foo.bar",          "foo.bar",             "foo.baz foo.ba foo.barr Foo.bar");
        check("*",                "foo.bar *",           "");
        check("*.*",              "foo.bar . a.b.c",     "foo");
        check("f*b*r",            "foobar fbar fbarbar", "fobaz bar");
        check("*.log",            "x.log x.log.log",     "x.log.gz");
        check("f???bar",          "foo.bar",             "fo.bar");
        check("?",                "a ?",                 "ab é");
        check("[fg]???bar",       "foo.bar",             "hoo.bar Goo.bar");
        check("[!gh]*bar",        "foo.bar",             "goo.bar");
        check("*.d",              "foo.d",               "foo.di");
        assert!(glob_matches("", "") && glob_matches("", "*") && !glob_matches("", "?"));
    }

    #[test]
    fn alternatives() {
        check("bar.{foo,bif}z",         "bar.fooz bar.bifz",     "bar.barz bar.foo");
        check("bar.{biz,,baz}foo",      "bar.foo bar.bizfoo",    "bar.bizz");
        check("bar.{}foo",              "bar.foo",               "bar.{}foo");
        check("bar.{ar,,fo}o",          "bar.foo bar.o bar.aro", "bar.fo");
        check("foo{b}",                 "foob",                  "foo foo{b}");
        check("file-{a,{b,c}}.txt",     "file-a.txt file-c.txt", "file-d.txt");
        check("{x,{y,{z,w}}}",          "x y z w",               "v");
        check("{a,ab}c",                "ac abc",                "ab");
        check("{a*,b}c",                "ac abac bc acc",        "b");
        check("{a\\,b,c}",              "a,b c",                 "a b");
        check("{a,b",                   "{a,b",                  "a b");
        check("a}",                     "a}",                    "a");
    }

    #[test]
    fn escapes() {
        for special in ["*", "?", "[", "]", "{", "}", "\\"] {
            check(&format!("\\{special}"), special, "a ab");
        }
        check("test\\**",          "test* test*abc",  "test testabc");
        check("a\\[b\\]c",         "a[b]c",           "abc");
        check("a\\",               "a\\",             "a");
    }

    #[test]
    fn sets() {
        check("[a-zA-Z]",      "a Z",       "0 [ -");
        check("[a-z0-9_]",     "x 5 _",     "X -");
        check("[!a-z]",        "A 0",       "a m");
        check("[a-a]",         "a",         "b -");
        check("[-]",           "-",         "a");
        check("[a-]",          "- a",       "b ]");
        check("[z-a]",         "",          "a m z -");
        check("[]a]",          "] a",       "b");
        check("[!]a]",         "b",         "] a");
        check("[\\]a-z]",      "] a b z",   "\\ 0");
        check("[a\\-z]",       "a - z",     "b \\");
        check("[+-\\]]",       "+ A \\ ]", "a A]");
        check("[a-\\]]",       "]",         "a \\ a]");
        check("[",             "[",         "a");
        check("a[]",           "a[]",       "a");
        check("[a",            "[a",        "a");
    }

    #[test]
    fn classes() {
        for (class, inside, outside) in [
            ("alpha",  "aZ",           "5_ "),
            ("digit",  "09",           "a"),
            ("alnum",  "a5",           "_-"),
            ("space",  " \t\n\r\x0b",  "a"),
            ("blank",  " \t",          "\na"),
            ("upper",  "A",            "a"),
            ("lower",  "az",           "A"),
            ("xdigit", "09aF",         "g"),
            ("punct",  "._!",          "a "),
            ("graph",  "a!",           " "),
            ("print",  "a ",           "\t"),
            ("cntrl",  "\t\n\x7f",     "a"),
        ] {
            let set = Glob::parse(format!("[[:{class}:]]").as_bytes());
            assert!(inside.bytes().all(|byte| set.matches(&[byte])), "{class}");
            assert!(!outside.bytes().any(|byte| set.matches(&[byte])), "{class}");
            assert!(!set.matches(b"\xc3"), "{class}");
        }
        check("[![:digit:]]",          "a",        "5");
        check("[a-z[:digit:]_]",       "a 5 _",    "A");
        check("test[[:digit:]].txt",   "test5.txt", "testA.txt");
        check("[[:none:]]",            "[] :] n]",  "none n");
    }

    #[test]
    fn only_patterns_without_wildcards_are_literal() {
        for pattern in ["", "foo.bar", "\\*", "foo\\?bar", "file with spaces"] {
            assert!(Glob::parse(pattern.as_bytes()).is_literal(), "{pattern}");
        }
        for pattern in ["*", "*.txt", "test?", "[a-z]", "{foo,bar}"] {
            assert!(!Glob::parse(pattern.as_bytes()).is_literal(), "{pattern}");
        }
        assert_eq!(Glob::literal(b"a*[b]"), Glob::parse(b"a\\*\\[b\\]"));
    }

    fn names(path: &str) -> Vec<&[u8]> {
        path.split('/').filter(|name| !name.is_empty()).map(str::as_bytes).collect()
    }

    #[test]
    fn rules_are_about_everything_below_their_path() {
        let rule = |pattern: &str| PathRule::parse(RuleKind::Prefer, OsStr::new(pattern), Path::new("/fs/")).unwrap();
        for (pattern, matching, other) in [
            ("/fs/a",         "/a /a/b /a/b/c",         "/ /b /b/a /ab"),
            ("/fs/a/../b/.",  "/b",                     "/a /a/b"),
            ("/fs",           "/ /a",                   ""),
            ("/fs/*.d/x",     "/a.d/x /a.d/x/y",        "/a.d /a/a.d/x"),
            ("/fs/**/x",      "/x /a/x /a/b/x/c",       "/ /a/b"),
            ("/fs/a/**/b",    "/a/b /a/c/d/b/e",        "/b /a/c"),
            ("/a/b",          "/a/b",                   "/b"),
            ("/fsx/b",        "/fsx/b",                 "/b"),
        ] {
            for path in matching.split_whitespace() {
                assert!(rule(pattern).matches(&names(path)), "{pattern} should match {path}");
            }
            for path in other.split_whitespace() {
                assert!(!rule(pattern).matches(&names(path)), "{pattern} should not match {path}");
            }
        }
    }

    #[test]
    fn an_empty_pattern_is_an_error() {
        assert!(PathRule::parse(RuleKind::Prefer, OsStr::new(""), Path::new("/fs")).is_err());
    }

    #[test]
    fn exact_rules_are_recognized() {
        let rule = PathRule::exact(RuleKind::Ignore, names("/a/b[1]"));
        assert!(rule.is_exactly(&names("/a/b[1]")));
        assert!(rule.matches(&names("/a/b[1]/c")) && !rule.is_exactly(&names("/a/b[1]/c")));
        assert!(!rule.is_exactly(&names("/a")) && !rule.is_exactly(&names("/a/b1")));
        let rule = PathRule::parse(RuleKind::Ignore, OsStr::new("/fs/*"), Path::new("/fs")).unwrap();
        assert!(!rule.is_exactly(&names("/a")));
    }

    #[test]
    fn paths_are_normalized_without_looking_at_the_filesystem() {
        for (path, normalized) in [
            ("/a//b/./c/../d/", "/a/b/d"),
            ("/../a",           "/a"),
            ("/",               "/"),
            ("a/..",            "."),
            (".",               "."),
            ("",                "."),
            ("../a/../../b",    "../../b"),
            ("./mnt/",          "mnt"),
        ] {
            assert_eq!(normalize(Path::new(path)), Path::new(normalized), "{path}");
        }
    }
}
