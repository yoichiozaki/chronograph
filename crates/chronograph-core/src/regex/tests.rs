//! Regular-expression tests: the examples of XPath F&O 3.1 (`fn:matches`, `fn:replace`, the
//! flags), XML Schema classes, errors, linear time, and a differential test against an
//! independent backtracking matcher on random patterns.

use super::Regex;

fn matches(text: &str, pattern: &str, flags: &str) -> bool {
    Regex::new(pattern, flags)
        .unwrap_or_else(|e| panic!("{pattern:?}: {e}"))
        .is_match(text)
}

fn replace(text: &str, pattern: &str, replacement: &str, flags: &str) -> String {
    Regex::new(pattern, flags)
        .unwrap_or_else(|e| panic!("{pattern:?}: {e}"))
        .replace(text, replacement)
        .unwrap_or_else(|e| panic!("{pattern:?} / {replacement:?}: {e}"))
}

fn rejected(pattern: &str, flags: &str) -> String {
    match Regex::new(pattern, flags) {
        Ok(_) => panic!("{pattern:?} with flags {flags:?} was accepted"),
        Err(e) => e.to_string(),
    }
}

const POEM: &str = "Kaum hat dies der Hahn gesehen,\nFängt er auch schon an zu krähen:\nKikeriki! Kikikerikih!!\nTschi, tschi, tschi, tschi!";

#[test]
fn xpath_matches_examples() {
    assert!(matches("abracadabra", "bra", ""));
    assert!(matches("abracadabra", "^a.*a$", ""));
    assert!(!matches("abracadabra", "^bra", ""));
    assert!(!matches(POEM, "Kaum.*krähen", ""));
    assert!(matches(POEM, "Kaum.*krähen", "s"));
    assert!(matches(POEM, "^Kaum.*gesehen,$", "m"));
    assert!(!matches(POEM, "^Kaum.*gesehen,$", ""));
    assert!(matches(POEM, "kiki", "i"));
    assert!(matches("helloworld", "hello world", "x"));
    assert!(!matches("helloworld", "hello[ ]world", "x"));
    assert!(matches("hello world", "hello\\ sworld", "x"));
    assert!(!matches("hello world", "hello world", "x"));
    assert!(!matches("abcd", ".*", "q"));
    assert!(matches("Mr. B. Obama", "B. OBAMA", "iq"));
}

#[test]
fn xpath_replace_examples() {
    assert_eq!(replace("abracadabra", "bra", "*", ""), "a*cada*");
    assert_eq!(replace("abracadabra", "a.*a", "*", ""), "*");
    assert_eq!(replace("abracadabra", "a.*?a", "*", ""), "*c*bra");
    assert_eq!(replace("abracadabra", "a", "", ""), "brcdbr");
    assert_eq!(
        replace("abracadabra", "a(.)", "a$1$1", ""),
        "abbraccaddabbra"
    );
    assert_eq!(replace("AAAA", "A+", "b", ""), "b");
    assert_eq!(replace("AAAA", "A+?", "b", ""), "bbbb");
    assert_eq!(replace("darted", "^(.*?)d(.*)$", "$1c$2", ""), "carted");
    assert_eq!(
        replace("abcd", "(ab)|(a)", "[1=$1][2=$2]", ""),
        "[1=ab][2=]cd"
    );
    assert_eq!(replace("a\\b\\c", "\\", "\\\\", "q"), "a\\\\b\\\\c");
    assert_eq!(replace("a/b/c", "/", "$", "q"), "a$b$c");
    let e = Regex::new(".*?", "").unwrap().replace("abracadabra", "$1");
    assert!(e.unwrap_err().to_string().contains("empty string"));
    // The last iteration of a repeated group is captured; numbers beyond the groups.
    assert_eq!(replace("abc", "(.)+", "$1", ""), "c");
    assert_eq!(replace("abc", "(b)", "<$12>", ""), "a<b2>c");
    assert_eq!(replace("abc", "(b)", "<$5>", ""), "a<>c");
    assert_eq!(replace("abc", "(?:b)", "<$1>", ""), "a<>c");
    assert_eq!(replace("a$c", "\\$", "\\$\\\\", ""), "a$\\c");
    for bad in ["$", "\\x", "a\\", "$x"] {
        let e = Regex::new("b", "")
            .unwrap()
            .replace("abc", bad)
            .unwrap_err();
        assert!(e.to_string().contains("invalid replacement"), "{bad}: {e}");
    }
}

#[test]
fn group_numbers_take_all_the_digits_after_the_dollar() {
    // The rules of fn:replace, word for word (F&O 2.0, 7.6.3 and F&O 3.1, 5.6.4): "S is the number
    // of parenthesized sub-expressions in the regular expression, and N is the decimal number
    // formed by taking all the digits that consecutively follow the $ character".
    fn expand(digits: &str, s: usize, matched: &str) -> String {
        let n: u128 = digits.parse().unwrap();
        if n == 0 {
            // "the variable is replaced by the substring matched by the regular expression as a
            // whole"
            matched.to_string()
        } else if n <= s as u128 {
            // "... by the substring captured by the Nth parenthesized sub-expression"
            matched[n as usize - 1..n as usize].to_string()
        } else if n <= 9 {
            // "... by the zero-length string"
            String::new()
        } else {
            // "the last digit of N is taken to be a literal character [...], and the rules are
            // reapplied using the number N formed by stripping off this last digit"
            let (rest, last) = digits.split_at(digits.len() - 1);
            expand(rest, s, matched) + last
        }
    }
    let letters = "abcdefghijkl";
    let short =
        (1..=3).flat_map(|n| (0..10usize.pow(n)).map(move |i| format!("{i:0n$}", n = n as usize)));
    let mut numbers: Vec<String> = short.collect();
    numbers.extend(
        [
            "00012",
            "0000000000000000000000000000001",
            "123456789012345678901234567890",
        ]
        .map(String::from),
    );
    assert_eq!(numbers.len(), 1113);
    for s in 0..=letters.len() {
        let groups: String = letters[..s].chars().map(|c| format!("({c})")).collect();
        let re = Regex::new(&format!("{groups}{}", &letters[s..]), "").unwrap();
        for digits in &numbers {
            assert_eq!(
                re.replace(letters, &format!("${digits}")).unwrap(),
                expand(digits, s, letters),
                "${digits} with {s} groups"
            );
        }
    }
    // A digit after the match needs a group: `$00` is `$0`.
    assert_eq!(replace("ab", "ab", "$00", ""), "ab");
    assert_eq!(replace("ab", "(ab)", "$10", ""), "ab0");
}

#[test]
fn case_insensitivity_follows_case_variants() {
    // A range matches the case variants of its characters, also in subtractions and
    // negations; categories are unaffected.
    assert!(matches("k", "^[A-Z]$", "i"));
    assert!(matches("\u{212A}", "^[A-Z]$", "i"));
    assert!(matches("\u{212A}", "^k$", "i"));
    assert!(matches("B", "^[A-Z-[IO]]$", "i") && matches("b", "^[A-Z-[IO]]$", "i"));
    assert!(!matches("i", "^[A-Z-[IO]]$", "i") && !matches("O", "^[A-Z-[IO]]$", "i"));
    assert!(!matches("q", "^[^Q]$", "i") && matches("r", "^[^Q]$", "i"));
    assert!(!matches("a", "\\p{Lu}", "i"));
    assert!(matches("ÉCOLE", "^école$", "i"));
    assert!(!matches("k", "^[A-Z]$", ""));
}

#[test]
fn multi_line_anchors_follow_xpath() {
    // `$` matches before a newline, and at the end only without a final newline; `^` after a
    // newline that is not the last character.
    let ends = |text: &str| {
        let re = Regex::new("$", "m").unwrap();
        let mut out = Vec::new();
        for i in 0..=text.len() {
            if let Some(m) = re.find_at(text, i)
                && !out.contains(&m.start())
            {
                out.push(m.start());
            }
        }
        out
    };
    assert_eq!(ends("ab\ncd"), vec![2, 5]);
    assert_eq!(ends("ab\n"), vec![2]);
    assert_eq!(ends(""), vec![0]);
    assert!(matches("ab\n", "b$", "m"));
    assert!(!matches("ab\n", "b$", ""));
    assert!(!matches("ab\n", "\\n^", "m"));
    assert!(matches("ab\nc", "\\n^c", "m"));
    assert!(matches("a\r\nb", "^a.$", "ms") && !matches("a\r\nb", "a.", ""));
}

#[test]
fn xml_schema_classes() {
    assert!(matches("٣", "^\\d$", ""));
    assert!(!matches("Ⅻ", "^\\d$", ""));
    assert!(matches("x_1", "^\\w\\W\\d$", ""));
    assert!(matches("é", "^\\w$", "") && !matches("!", "\\w", ""));
    assert!(matches(":a-1", "^\\i\\c*$", "") && !matches("1a", "^\\i", ""));
    assert!(matches(" \t", "^\\s+$", "") && !matches("\u{A0}", "\\s", ""));
    assert!(matches("é", "^\\p{IsLatin-1Supplement}$", ""));
    assert!(matches("é", "^\\P{IsBasicLatin}$", ""));
    assert!(matches("aé", "^[\\p{L}-[\\p{IsLatin-1Supplement}]]é$", ""));
    assert!(matches("-", "^[-a]$", "") && matches("-", "^[a-]$", ""));
    assert!(matches("b", "^[a-z-[aeiou]]$", "") && !matches("e", "^[a-z-[aeiou]]$", ""));
    assert!(matches("^", "^[\\^]$", "") && matches("x^", "^[x^]+$", ""));
    assert!(matches("$", "^\\$$", ""));
    assert!(matches("a{b}", "^a\\{b\\}$", ""));
    assert!(matches("a]", "^a[\\]]$", ""));
}

/// What character class expressions mean, from the grammar of XML Schema 1.1 Part 2 (appendix G.4.1) and
/// the rules in its text.
mod classes {
    pub(super) const TOKENS: [&str; 8] = ["a", "c", "-", "^", "[", "]", "\\d", "\\-"];
    /// Characters to look for, `b` and `B` between others.
    pub(super) const CHARS: [char; 9] = ['a', 'b', 'c', 'B', '-', '^', '[', ']', '7'];

    type Members = [bool; CHARS.len()];

    fn members(has: impl Fn(char) -> bool) -> Members {
        CHARS.map(has)
    }

    fn joined(mut a: Members, b: Members, both: impl Fn(bool, bool) -> bool) -> Members {
        a.iter_mut().zip(b).for_each(|(x, y)| *x = both(*x, y));
        a
    }

    /// `singleChar`: an escaped character, or one other than `\`, `[` and `]`.
    fn single(token: &str) -> Option<char> {
        match token {
            "[" | "]" | "\\d" => None,
            _ => token.chars().last(),
        }
    }

    /// `charClassExpr ::= '[' charGroup ']'`, in every way in which the tokens are one.
    pub(super) fn expression(tokens: &[&str]) -> Vec<Members> {
        let ["[", group @ .., "]"] = tokens else {
            return Vec::new();
        };
        // "If the first character in a charGroup is '^', this is taken as indicating that the
        // charGroup starts with a negCharGroup."
        let negative = group.first() == Some(&"^");
        let start = 1 + usize::from(negative);
        // "A '-' character is recognized as a subtraction operator if it is immediately followed by a
        // '['": a '[' is nowhere else.
        let operator = group.windows(2).position(|pair| pair == ["-", "["]);
        let (end, subtracted) = match operator {
            None => (tokens.len() - 1, vec![members(|_| false)]),
            Some(i) => (1 + i, expression(&group[i + 1..])),
        };
        let mut found = Vec::new();
        for positive in parts(tokens, start, end) {
            let base = positive.map(|x| x != negative);
            found.extend(subtracted.iter().map(|s| joined(base, *s, |x, y| x && !y)));
        }
        found
    }

    /// `posCharGroup ::= ( charGroupPart )+` from one token to another.
    fn parts(tokens: &[&str], start: usize, end: usize) -> Vec<Members> {
        let mut found = Vec::new();
        for (next, part) in part(tokens, start) {
            if next == end {
                found.push(part);
            } else if next < end {
                let others = parts(tokens, next, end).into_iter();
                found.extend(others.map(|o| joined(part, o, |x, y| x || y)));
            }
        }
        found
    }

    /// `charGroupPart ::= singleChar | charRange | charClassEsc`, each with where it ends.
    fn part(tokens: &[&str], i: usize) -> Vec<(usize, Members)> {
        if tokens[i] == "\\d" {
            return vec![(i + 1, members(|c| c == '7'))];
        }
        let Some(c) = single(tokens[i]) else {
            return Vec::new();
        };
        let mut found = vec![(i + 1, members(|x| x == c))];
        if tokens.get(i + 1) == Some(&"-") {
            // "If a charGroupPart starts with a singleChar and this is immediately followed by a hyphen,
            // then the following rules apply."
            let after = &tokens[i + 2..];
            let itself = matches!(after, ["[", ..] | ["]", ..] | ["-", "[", ..]);
            // "Otherwise, the hyphen must be immediately followed by some singleChar other than a hyphen."
            if !itself {
                found.clear();
                if let Some(end) = after.first().filter(|t| **t != "-").and_then(|t| single(t)) {
                    found.push((i + 3, members(|x| (c..=end).contains(&x))));
                }
            }
        }
        // "It is an error if either of the two singleChars in a charRange is a SingleCharNoEsc comprising
        // an unescaped hyphen." And we take a range that ends before it starts for a mistake.
        found.retain(|(next, _)| {
            *next == i + 1
                || (tokens[i] != "-" && single(tokens[i + 2]).is_some_and(|end| c <= end))
        });
        found
    }
}

#[test]
fn hyphens_and_carets_in_classes_follow_xml_schema() {
    // The examples of the specification: `[a-k-z]` is no mistake, `[^]` and `[--z]` are.
    assert!(matches("a-kz", "^[a-k-z]+$", "") && !matches("m", "[a-k-z]", ""));
    assert!(matches("-", "^[--]$", "") && matches("^", "^[^a]$", "") && !matches("^", "[^^]", ""));
    // Every class of up to five tokens.
    let (mut valid, mut invalid) = (0, 0);
    let mut lists: Vec<Vec<&str>> = vec![Vec::new()];
    for _ in 0..5 {
        let longer = |list: &Vec<&'static str>| {
            let list = list.clone();
            classes::TOKENS.map(move |t| [&list[..], &[t]].concat())
        };
        lists = lists.iter().flat_map(longer).collect();
        for list in &lists {
            let tokens = [&["["], &list[..], &["]"]].concat();
            // Not a class and something behind it.
            let mut open = 0;
            let closed = tokens.iter().position(|t| {
                open += i32::from(*t == "[") - i32::from(*t == "]");
                open == 0
            });
            if closed.is_some_and(|i| i + 1 < tokens.len()) {
                continue;
            }
            let class = tokens.concat();
            let meanings = classes::expression(&tokens);
            assert!(
                meanings.len() < 2,
                "the rules do not tell what {class} means"
            );
            match (Regex::new(&format!("^{class}$"), ""), meanings.first()) {
                (Ok(regex), Some(members)) => {
                    let got = classes::CHARS.map(|c| regex.is_match(c.encode_utf8(&mut [0; 4])));
                    assert_eq!(got, *members, "{class}");
                    valid += 1;
                }
                (Err(_), None) => invalid += 1,
                (got, expected) => panic!("{class}: {got:?}, not {expected:?}"),
            }
        }
    }
    assert!(valid > 5_000 && invalid > 5_000, "{valid} {invalid}");
}

#[test]
fn invalid_patterns_are_rejected_with_positions() {
    for (pattern, flags, needle) in [
        ("(a", "", "unbalanced '('"),
        ("a)", "", "unbalanced ')'"),
        ("*a", "", "nothing to repeat"),
        ("a**", "", "nothing to repeat"),
        ("a{2,1}", "", "below its minimum"),
        ("a{1001}", "", "at most 1000"),
        ("a{", "", "needs a number"),
        ("a}", "", "must be escaped"),
        ("a]", "", "must be escaped"),
        ("(a)\\1", "", "back-references"),
        ("(?=a)", "", "non-capturing"),
        ("[a", "", "unterminated"),
        ("[]", "", "empty character class"),
        ("[^]", "", "empty character class"),
        ("[--z]", "", "'-' must be escaped as the start of a range"),
        ("[a--z]", "", "'-' must be escaped as the end of a range"),
        ("[a--]", "", "'-' must be escaped as the end of a range"),
        ("[a-\\d]", "", "must end with a single character"),
        ("[-[a]]", "", "needs a group before it"),
        ("[z-a]", "", "out of order"),
        ("[a[b]]", "", "'[' must be escaped"),
        ("\\p{Foo}", "", "unknown character property"),
        ("\\q", "", "invalid escape"),
        ("a\\", "", "unfinished escape"),
        ("a", "g", "invalid flag"),
    ] {
        let e = rejected(pattern, flags);
        assert!(e.contains(needle), "{pattern:?}: {e}");
    }
}

#[test]
fn errors_name_a_character_of_the_pattern_as_written() {
    // `▸` marks the character (or the end of the pattern).
    let deep = format!("{}▸(", "( ".repeat(128));
    for (marked, flags, message) in [
        ("ab(c▸", "", "unbalanced '('"),
        ("ab▸)", "", "unbalanced ')'"),
        ("ab▸)", "x", "unbalanced ')'"),
        ("a   b ▸)", "x", "unbalanced ')'"),
        ("a [b ] ▸)", "x", "unbalanced ')'"),
        ("\t𝒳\r\n [ \t^] \n ▸)", "x", "unbalanced ')'"),
        ("\t𝒳 [ \t^] ▸)", "", "unbalanced ')'"),
        (" a * ▸* ", "x", "nothing to repeat"),
        ("( a  ▸", "x", "unbalanced '('"),
        (" ▸[ a", "x", "unterminated character class"),
        (" [ é ▸z-a]", "x", "out of order"),
        ("a [^▸]", "x", "empty character class"),
        ("[a-c▸--z]", "", "as the start of a range"),
        ("[a-▸-]", "", "as the end of a range"),
        ("a ▸{ 2 , 1 }", "x", "below its minimum"),
        ("a { ▸1001 }", "x", "at most 1000"),
        ("( a ) ▸\\ 1", "x", "back-references"),
        ("a \\p{ ▸Foo }", "x", "unknown character property \"Foo\""),
        (deep.as_str(), "x", "nested more than 128 levels deep"),
    ] {
        let pattern = marked.replace('▸', "");
        let at = marked.chars().position(|c| c == '▸').unwrap();
        let e = rejected(&pattern, flags);
        assert!(
            e.contains(message) && e.contains(&format!("{pattern:?} at character {at}: ")),
            "{marked:?}: {e}"
        );
    }
}

#[test]
fn nesting_is_limited_and_needs_no_stack() {
    let checks = || {
        let groups = |n: usize| format!("{}x{}", "(".repeat(n), ")".repeat(n));
        let loops = |n: usize| format!("{}x{}", "(a|b".repeat(n), ")*c".repeat(n));
        // `a - (a - ... - (a - b))`, which has an `a` for an odd number of subtractions.
        let classes = |n: usize| format!("{}[b]{}", "[a-".repeat(n), "]".repeat(n));
        let class_in_groups = |n: usize| format!("{}[a-[b]]{}", "(?:".repeat(n), ")".repeat(n));
        assert!(matches("x", &groups(128), ""));
        assert!(matches("c", &loops(128), "") && !matches("x", &loops(128), ""));
        assert!(matches("a", &classes(127), "") && !matches("a", &classes(128), ""));
        assert!(matches("a", &class_in_groups(127), ""));
        assert!(matches(
            "a",
            &class_in_groups(128).replace("a-[b]", "ab"),
            ""
        ));
        for (pattern, open) in [
            (groups(129), 128),
            (groups(100_000), 128),
            ("(".repeat(100_000), 128),
            (loops(100_000), 4 * 128),
            (classes(129), 3 * 129),
            (classes(100_000), 3 * 129),
            (class_in_groups(128), 3 * 128 + 3),
        ] {
            let e = rejected(&pattern, "");
            assert!(
                e.ends_with(&format!(
                    "at character {open}: groups and character class subtractions are nested more \
                     than 128 levels deep"
                )),
                "{open}: {}",
                &e[e.len() - 120..]
            );
        }
        // Nothing repeated a thousand times, a thousand times over, is still nothing.
        let nothing = (0..100).fold("(?:)".to_string(), |p, _| format!("(?:{p}){{1000}}"));
        assert!(matches("", &nothing, ""));
    };
    // Far too little for any function that would recurse once per level.
    std::thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(checks)
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn matching_takes_linear_time() {
    let long = "a".repeat(20_000);
    let start = std::time::Instant::now();
    assert!(!matches(&long, "(a*)*b", ""));
    assert!(!matches(&long, "(a|aa)*c", ""));
    assert!(!matches(&long, "^(a?){30}a{30}b$", ""));
    // Every match is found in one pass, although `a.*b` reads on to the end after each `a`.
    let long = "a".repeat(100_000);
    assert_eq!(replace(&long, "a.*b|a", "y", ""), "y".repeat(100_000));
    assert_eq!(
        replace(&long, "(a+)b|a(a)", "<$1$2>", ""),
        "<a>".repeat(50_000)
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
    assert!(rejected("(((a{100}){100}){100})", "").contains("too large"));
}

#[test]
fn hostile_patterns_take_little_time_and_memory() {
    let start = std::time::Instant::now();
    // Thousands of groups: a replacement keeps the positions of those it uses.
    let groups = |n: usize| format!("{}z", "(a)?".repeat(n));
    assert_eq!(replace("aaz", &groups(12_000), "y", ""), "y");
    assert_eq!(replace("aaz", &groups(12_000), "$2-$1$12000", ""), "a-a");
    // One that uses hundreds works, and one that would need gigabytes is an error.
    let all = |n: usize| (1..=n).map(|g| format!("${g}")).collect::<String>();
    assert_eq!(replace("aaz-az", &groups(700), &all(700), ""), "aa-a");
    let e = Regex::new(&groups(12_000), "")
        .unwrap()
        .replace("z", &all(12_000));
    let e = e.unwrap_err().to_string();
    assert!(e.ends_with("it uses 12000 groups, too many for a pattern of 48004 instructions"));
    // The copies of a repeated part share their sets, and equal escapes are one set.
    let words = format!("^{}$", "\\w".repeat(40_000));
    assert!(matches(&"é".repeat(40_000), &words, "") && !matches("é", &words, ""));
    assert!(!matches("z", "(\\w{1000}){99}", ""));
    // A class of many characters is merged once, not once per character; one that would take
    // hundreds of megabytes is an error.
    let ideographs: String = (0x4E00..0x9FFF)
        .step_by(2)
        .filter_map(char::from_u32)
        .collect();
    assert!(
        matches("一", &format!("[{ideographs}]"), "")
            && !matches("丁", &format!("[{ideographs}]"), "")
    );
    assert!(rejected(&"[\\w-]".repeat(20_000), "").contains("too large"));
    // Many matches of a large pattern share their memory.
    assert_eq!(
        replace(&"a".repeat(20_000), "a|(b{1000}){99}", "y", ""),
        "y".repeat(20_000)
    );
    assert!(start.elapsed() < std::time::Duration::from_secs(20));
}

/// The result of `run`, the most positions that matchers held for it, and how many characters they read.
fn counted<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
    use super::vm::count;
    count::PEAK.set(0);
    count::READ.set(0);
    let result = run();
    (result, count::PEAK.get(), count::READ.get())
}

#[test]
fn matches_that_wait_take_little_memory_and_time() {
    let (n, k) = (20_000, 64);
    let groups = "()".repeat(k);
    let references: String = (1..=k + 2).map(|g| format!("${g}")).collect();
    let a = "a".repeat(n);
    let each = "<a>".repeat(n);
    // The matches of single characters wait for a `z` as far as `.*` reads. All positions of their groups
    // would be more than a matcher may hold.
    assert!(n * 2 * (k + 1) > super::MAX_POSITIONS);
    for (text, pattern, expected, waits) in [
        (a.clone(), format!("()(a){groups}"), each.clone(), false),
        (a.clone(), format!("a.*(z)|(a){groups}"), each.clone(), true),
        (
            format!("{a}z"),
            format!("a.*(z)|(a){groups}"),
            "<z>".into(),
            true,
        ),
        (
            format!("{a}\n{a}z{a}"),
            format!("a.*(z)|(a){groups}"),
            format!("{each}\n<z>{each}"),
            true,
        ),
    ] {
        let regex = Regex::new(&pattern, "").unwrap();
        let replacement = format!("<{references}>");
        let (result, held, read) = counted(|| regex.replace(&text, &replacement).unwrap());
        assert!(result == expected, "{pattern}: {} characters", result.len());
        // Two positions for each match that waits, and those of the search; or none waits.
        let most = if waits {
            super::MAX_POSITIONS + 2 * n
        } else {
            0
        };
        assert!(held <= most + 1_000, "{held} positions for {pattern}");
        // Once until it gives up, once for the extents, and once for the groups.
        let times = if waits { 3 } else { 1 };
        assert!(
            read <= times * text.len(),
            "{read} characters for {pattern}"
        );
    }
}

#[test]
fn finds_are_leftmost_first() {
    let re = Regex::new("a|ab", "").unwrap();
    assert_eq!(re.find("xab").map(|m| m.range()), Some(1..2));
    let re = Regex::new("ab|a", "").unwrap();
    assert_eq!(re.find("xab").map(|m| m.as_str()), Some("ab"));
    let re = Regex::new("b*?", "").unwrap();
    assert_eq!(re.find("bbb").map(|m| m.range()), Some(0..0));
    let re = Regex::new("é+", "").unwrap();
    assert_eq!(re.find("xéé!").map(|m| m.range()), Some(1..5));
    assert_eq!(Regex::new("(a)(?:b)(c)", "").unwrap().group_count(), 2);
    assert!(Regex::new("", "").unwrap().is_match("anything"));
    // Loops whose body matches the empty string: the language and the leftmost start are
    // exact; the end can differ from backtracking engines (documented).
    let re = Regex::new("(?:a*?)+", "").unwrap();
    assert_eq!(re.find("aab").map(|m| m.start()), Some(0));
    let re = Regex::new("(a|)+b", "").unwrap();
    assert_eq!(re.find("aab").map(|m| m.range()), Some(0..3));
}

/// A small independent model: random patterns over `a`, `b` and `c` with their reference
/// semantics, matched by backtracking in leftmost-first order.
mod model {
    #[derive(Clone, Debug)]
    pub(super) enum Re {
        Char(char),
        Class(Vec<char>, bool),
        Dot,
        Start,
        End,
        Group(Box<Re>, usize),
        Cat(Vec<Re>),
        Alt(Vec<Re>),
        Rep(Box<Re>, usize, Option<usize>, bool),
    }

    pub(super) struct Rng(pub(super) u64);

    impl Rng {
        pub(super) fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// A random pattern. Unbounded loops over a body that can match the empty string are where
    /// Pike VMs and backtracking engines legitimately differ (see the module documentation);
    /// without `nullable_loops`, they are bounded.
    pub(super) fn generate(
        rng: &mut Rng,
        depth: u32,
        groups: &mut usize,
        nullable_loops: bool,
    ) -> Re {
        let leaf = depth == 0 || rng.below(3) == 0;
        if leaf {
            return match rng.below(8) {
                0..=3 => Re::Char(b"abc"[rng.below(3) as usize] as char),
                4 => {
                    let mut set: Vec<char> = "abc".chars().filter(|_| rng.below(2) == 0).collect();
                    if set.is_empty() {
                        set.push('a');
                    }
                    Re::Class(set, rng.below(3) == 0)
                }
                5 => Re::Dot,
                6 => Re::Start,
                _ => Re::End,
            };
        }
        match rng.below(4) {
            0 => {
                *groups += 1;
                let k = *groups;
                Re::Group(
                    Box::new(generate(rng, depth - 1, groups, nullable_loops)),
                    k,
                )
            }
            1 => Re::Cat(
                (0..2 + rng.below(2))
                    .map(|_| generate(rng, depth - 1, groups, nullable_loops))
                    .collect(),
            ),
            2 => Re::Alt(
                (0..2)
                    .map(|_| generate(rng, depth - 1, groups, nullable_loops))
                    .collect(),
            ),
            _ => {
                let (min, max) = match rng.below(4) {
                    0 => (0, None),
                    1 => (1, None),
                    2 => (0, Some(1)),
                    _ => {
                        let lo = rng.below(3) as usize;
                        (lo, Some(lo + rng.below(3) as usize))
                    }
                };
                // Quantified anchors and groups are fine in the syntax; keep the atom grouped.
                let inner = match generate(rng, depth - 1, groups, nullable_loops) {
                    r @ (Re::Group(..) | Re::Char(_) | Re::Class(..) | Re::Dot) => r,
                    r => Re::Group(Box::new(r), usize::MAX),
                };
                let max = match max {
                    None if !nullable_loops && nullable(&inner) => {
                        Some(min + rng.below(3) as usize)
                    }
                    m => m,
                };
                Re::Rep(Box::new(inner), min, max, rng.below(3) != 0)
            }
        }
    }

    pub(super) fn nullable(r: &Re) -> bool {
        match r {
            Re::Char(_) | Re::Class(..) | Re::Dot => false,
            Re::Start | Re::End => true,
            Re::Group(inner, _) => nullable(inner),
            Re::Cat(items) => items.iter().all(nullable),
            Re::Alt(branches) => branches.iter().any(nullable),
            Re::Rep(inner, min, _, _) => *min == 0 || nullable(inner),
        }
    }

    pub(super) fn render(r: &Re, out: &mut String) {
        match r {
            Re::Char(c) => out.push(*c),
            Re::Class(set, neg) => {
                out.push('[');
                if *neg {
                    out.push('^');
                }
                out.extend(set.iter());
                out.push(']');
            }
            Re::Dot => out.push('.'),
            Re::Start => out.push('^'),
            Re::End => out.push('$'),
            Re::Group(inner, k) => {
                out.push_str(if *k == usize::MAX { "(?:" } else { "(" });
                render(inner, out);
                out.push(')');
            }
            Re::Cat(items) => {
                for i in items {
                    // Alternations inside a sequence need a group.
                    if let Re::Alt(_) = i {
                        out.push_str("(?:");
                        render(i, out);
                        out.push(')');
                    } else {
                        render(i, out);
                    }
                }
            }
            Re::Alt(branches) => {
                for (i, b) in branches.iter().enumerate() {
                    if i > 0 {
                        out.push('|');
                    }
                    render(b, out);
                }
            }
            Re::Rep(inner, min, max, greedy) => {
                render(inner, out);
                match (min, max) {
                    (0, None) => out.push('*'),
                    (1, None) => out.push('+'),
                    (0, Some(1)) => out.push('?'),
                    (lo, Some(hi)) => out.push_str(&format!("{{{lo},{hi}}}")),
                    (lo, None) => out.push_str(&format!("{{{lo},}}")),
                }
                if !greedy {
                    out.push('?');
                }
            }
        }
    }

    pub(super) type Caps = Vec<Option<(usize, usize)>>;

    /// Backtracking in continuation-passing style: `k` gets the position and captures after
    /// `r` and must say whether the rest of the pattern matched.
    fn m(
        r: &Re,
        s: &[char],
        i: usize,
        caps: &mut Caps,
        k: &mut dyn FnMut(usize, &mut Caps) -> bool,
    ) -> bool {
        match r {
            Re::Char(c) => i < s.len() && s[i] == *c && k(i + 1, caps),
            Re::Class(set, neg) => i < s.len() && set.contains(&s[i]) != *neg && k(i + 1, caps),
            Re::Dot => i < s.len() && s[i] != '\n' && s[i] != '\r' && k(i + 1, caps),
            Re::Start => i == 0 && k(i, caps),
            Re::End => i == s.len() && k(i, caps),
            Re::Group(inner, g) => {
                let g = *g;
                m(inner, s, i, caps, &mut |j, caps: &mut Caps| {
                    if g == usize::MAX {
                        return k(j, caps);
                    }
                    let old = caps[g];
                    caps[g] = Some((i, j));
                    if k(j, caps) {
                        return true;
                    }
                    caps[g] = old;
                    false
                })
            }
            Re::Cat(items) => cat(items, s, i, caps, k),
            Re::Alt(branches) => branches.iter().any(|b| m(b, s, i, caps, k)),
            Re::Rep(inner, min, max, greedy) => rep(inner, *min, *max, *greedy, s, i, caps, k),
        }
    }

    fn cat(
        items: &[Re],
        s: &[char],
        i: usize,
        caps: &mut Caps,
        k: &mut dyn FnMut(usize, &mut Caps) -> bool,
    ) -> bool {
        match items.split_first() {
            None => k(i, caps),
            Some((first, rest)) => m(first, s, i, caps, &mut |j, caps: &mut Caps| {
                cat(rest, s, j, caps, k)
            }),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rep(
        r: &Re,
        min: usize,
        max: Option<usize>,
        greedy: bool,
        s: &[char],
        i: usize,
        caps: &mut Caps,
        k: &mut dyn FnMut(usize, &mut Caps) -> bool,
    ) -> bool {
        if min > 0 {
            return m(r, s, i, caps, &mut |j, caps: &mut Caps| {
                rep(r, min - 1, max.map(|x| x - 1), greedy, s, j, caps, k)
            });
        }
        if max == Some(0) {
            return k(i, caps);
        }
        // An iteration of an unbounded loop must consume something (the Pike VM does not
        // re-enter a loop at the position it entered it); the optional copies of a bounded
        // repetition are separate instructions and may match the empty string.
        let unbounded = max.is_none();
        let more = |caps: &mut Caps, k: &mut dyn FnMut(usize, &mut Caps) -> bool| {
            m(r, s, i, caps, &mut |j, caps: &mut Caps| {
                (j > i || !unbounded) && rep(r, 0, max.map(|x| x - 1), greedy, s, j, caps, k)
            })
        };
        let order = if greedy { [true, false] } else { [false, true] };
        order
            .into_iter()
            .any(|iterate| if iterate { more(caps, k) } else { k(i, caps) })
    }

    /// The leftmost-first match at or after `from`: its span and the captures of groups 1.. in
    /// order.
    pub(super) fn find(
        r: &Re,
        groups: usize,
        text: &str,
        from: usize,
    ) -> Option<((usize, usize), Caps)> {
        let s: Vec<char> = text.chars().collect();
        for start in from..=s.len() {
            let mut caps: Caps = vec![None; groups + 1];
            let mut end = None;
            let mut best: Caps = Vec::new();
            if m(r, &s, start, &mut caps, &mut |j, caps: &mut Caps| {
                end = Some(j);
                best = caps.clone();
                true
            }) {
                return Some(((start, end.expect("end")), best));
            }
        }
        None
    }
}

fn random_text(rng: &mut model::Rng, alphabet: &[u8], most: u64) -> String {
    (0..rng.below(most + 1))
        .map(|_| alphabet[rng.below(alphabet.len() as u64) as usize] as char)
        .collect()
}

/// `text` with every match replaced by `<$1><$2>...`: `find` gives the first match at or after an
/// offset and the spans of its groups.
fn replaced_one_by_one(
    text: &str,
    mut find: impl FnMut(usize) -> Option<((usize, usize), model::Caps)>,
) -> String {
    let mut out = String::new();
    let mut copied = 0;
    while let Some(((start, end), groups)) = find(copied) {
        out.push_str(&text[copied..start]);
        for group in &groups[1..] {
            out.push_str(&format!("<{}>", group.map_or("", |(a, b)| &text[a..b])));
        }
        copied = end;
    }
    out + &text[copied..]
}

#[test]
fn random_patterns_agree_with_a_backtracking_model() {
    use model::*;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let (mut checked, mut replaced, mut again) = (0, 0, 0);
    for _ in 0..3000 {
        let mut groups = 0;
        let re = generate(&mut rng, 4, &mut groups, false);
        let mut pattern = String::new();
        render(&re, &mut pattern);
        let compiled = Regex::new(&pattern, "").unwrap_or_else(|e| panic!("{pattern}: {e}"));
        assert_eq!(compiled.group_count(), groups, "{pattern}");
        for _ in 0..8 {
            let text = random_text(&mut rng, b"abc", 9);
            let expected = find(&re, groups, &text, 0).map(|(span, _)| span);
            let got = compiled.find(&text).map(|m| (m.start(), m.end()));
            assert_eq!(got, expected, "find {pattern:?} in {text:?}");
            assert_eq!(
                compiled.is_match(&text),
                expected.is_some(),
                "{pattern:?} {text:?}"
            );
            if !compiled.is_match("") {
                // Every match, with its groups.
                let template: String = (1..=groups).map(|g| format!("<${g}>")).collect();
                let expected = replaced_one_by_one(&text, |from| find(&re, groups, &text, from));
                again += usize::from(replaced_with_any_room(
                    &compiled, &text, &template, &expected, &mut rng,
                ));
                replaced += 1;
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 24_000);
    assert!(replaced > 10_000 && again > 1_000, "{replaced} {again}");
}

/// Checks a replacement with much room for matches that wait, with none, and with some. Returns whether
/// it depends on the room how often the text is read.
fn replaced_with_any_room(
    regex: &Regex,
    text: &str,
    template: &str,
    expected: &str,
    rng: &mut model::Rng,
) -> bool {
    let some = rng.below(4 * (regex.size() * (regex.group_count() + 1)) as u64);
    let [most, ..] = [super::MAX_POSITIONS, 0, some as usize].map(|limit| {
        let (result, _, read) = counted(|| regex.replace_within(text, template, limit).unwrap());
        let pattern = regex.pattern();
        assert_eq!(
            result, expected,
            "replace {pattern:?} in {text:?} with {limit}"
        );
        read
    });
    counted(|| regex.replace_within(text, template, 0)).2 > most
}

#[test]
fn replacing_in_one_pass_equals_a_search_after_every_match() {
    // Also where the model does not follow: loops whose body can match the empty string, and
    // line anchors.
    let mut rng = model::Rng(0xD1B5_4A32_D192_ED03);
    let (mut replaced, mut again) = (0, 0);
    for _ in 0..3000 {
        let mut groups = 0;
        let re = model::generate(&mut rng, 4, &mut groups, true);
        let mut pattern = String::new();
        model::render(&re, &mut pattern);
        let compiled = Regex::new(&pattern, "m").unwrap();
        if compiled.is_match("") {
            continue;
        }
        let template: String = (1..=groups).map(|g| format!("<${g}>")).collect();
        let captured: Vec<usize> = (0..=groups).collect();
        for _ in 0..8 {
            let text = random_text(&mut rng, b"aabbc\n", 20);
            let next = |from: usize| {
                let mut found = None;
                super::Matcher::new(&compiled.program, &captured)
                    .unwrap()
                    .first(&text, from, |p| {
                        let span =
                            |g: usize| (p[2 * g] <= text.len()).then(|| (p[2 * g], p[2 * g + 1]));
                        found = Some((span(0).unwrap(), (0..=groups).map(span).collect()));
                    });
                found
            };
            let expected = replaced_one_by_one(&text, next);
            again += usize::from(replaced_with_any_room(
                &compiled, &text, &template, &expected, &mut rng,
            ));
            replaced += 1;
        }
    }
    assert!(replaced > 10_000 && again > 1_000, "{replaced} {again}");
}
