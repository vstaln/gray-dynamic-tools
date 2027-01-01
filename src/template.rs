//! Fill a `run` template without letting an argument become a command.
//!
//! On unix the shell never sees an argument's text as code: a string travels
//! in an environment variable and the hole becomes a quoted reference to it.
//! `cmd` on windows has no such thing, so there the text goes in quotes and
//! the characters that can get out of them are refused.

/// One argument, in the forms a hole may need.
pub struct Arg {
    /// A string's own text; for anything else the same as `json`.
    pub text: String,
    pub json: String,
    /// A number, `true`, `false` or `null`: safe to write anywhere.
    pub scalar: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Shell {
    Sh,
    Cmd,
}

/// The command to run and the variables it refers to.
#[derive(Debug, Default, PartialEq)]
pub struct Filled {
    pub script: String,
    pub env: Vec<(String, String)>,
}

/// Programs that read their argument as a command line of their own.
const INNER_SHELLS: &[&str] = &[
    "eval",
    "ssh",
    "su",
    "sh",
    "bash",
    "dash",
    "zsh",
    "ksh",
    "cmd",
    "powershell",
    "pwsh",
];

/// What surrounds a hole.
#[derive(Clone, Copy, PartialEq)]
enum Inside {
    Nothing,
    Single,
    Double,
    /// `$((…))`, where bash evaluates a variable's text as an expression.
    Arithmetic,
    /// `$(…)`, `(…)`.
    Parens,
    /// `` `…` ``
    Backticks,
    /// `${…}`
    Braces,
}

/// Replace every `{args.key}` hole. A missing key is an empty string; holes
/// that aren't a plain name are left as they are. `Err` says why this value
/// can't go where the template puts it.
pub fn fill(
    template: &str,
    shell: Shell,
    lookup: impl Fn(&str) -> Option<Arg>,
) -> Result<Filled, String> {
    match shell {
        Shell::Sh => fill_sh(template, lookup),
        Shell::Cmd => fill_cmd(template, lookup),
    }
}

/// `{args.key}` at the start of `s`: the key and the length of the hole.
fn hole(s: &str) -> Option<(&str, usize)> {
    let tail = s.strip_prefix("{args.")?;
    let key = &tail[..tail.find('}')?];
    let plain = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    plain.then_some((key, key.len() + 7))
}

fn missing() -> Arg {
    Arg {
        text: String::new(),
        json: "\"\"".into(),
        scalar: false,
    }
}

/// Characters no shell gives a meaning to.
fn is_inert(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-+=.,/:@".contains(c))
}

fn has_inner_shell(template: &str) -> bool {
    template
        .split(|c: char| c.is_whitespace() || ";|&()`'\"".contains(c))
        .map(|w| w.rsplit(['/', '\\']).next().unwrap_or(w))
        .map(|w| w.strip_suffix(".exe").unwrap_or(w))
        .any(|w| INNER_SHELLS.contains(&w))
}

fn inner_shell_error(key: &str) -> String {
    format!(
        "not run: {key} has characters that the inner shell in this tool's \"run\" would act on. \
         In the tool's file, put the inner command in single quotes with {{args.{key}}} bare \
         inside it, like: ssh host 'ls {{args.{key}}}'"
    )
}

fn fill_sh(template: &str, lookup: impl Fn(&str) -> Option<Arg>) -> Result<Filled, String> {
    let mut out = Filled::default();
    let inner_shell = has_inner_shell(template);
    let mut stack = vec![Inside::Nothing];
    // Double quotes seen so far inside the current '…'.
    let mut inner_quotes = 0;
    let bash_number_test = template.contains("[[")
        && ["-eq", "-ne", "-lt", "-le", "-gt", "-ge"]
            .iter()
            .any(|op| template.contains(op));
    let mut heredocs: Vec<Heredoc> = Vec::new();
    let mut at = 0;
    while let Some(c) = template[at..].chars().next() {
        let rest = &template[at..];
        let inside = *stack.last().unwrap_or(&Inside::Nothing);
        if let Some((key, len)) = hole(rest) {
            at += len;
            let arg = lookup(key).unwrap_or_else(missing);
            if arg.scalar {
                out.script.push_str(&arg.json);
                continue;
            }
            match inside {
                Inside::Single => {
                    if inner_shell && inner_quotes % 2 == 1 && !is_inert(&arg.text) {
                        return Err(inner_shell_error(key));
                    }
                    // JSON, as before, so that '{"q": {args.q}}' stays valid.
                    // `$`, `` ` `` and `'` are written as JSON escapes in case
                    // the quoted text is itself handed to a shell.
                    let json = arg
                        .json
                        .replace('$', "\\u0024")
                        .replace('`', "\\u0060")
                        .replace('\'', "\\u0027");
                    let name = format!("GRAY_JSON_{key}");
                    out.script.push_str(&format!("'\"${{{name}}}\"'"));
                    set(&mut out.env, name, json);
                }
                // bash evaluates these as expressions, and an expression can
                // hold a command, so only a plain value may go in.
                _ if stack.contains(&Inside::Arithmetic)
                    || stack.contains(&Inside::Braces)
                    || bash_number_test =>
                {
                    if !is_inert(&arg.text) {
                        return Err(format!("not run: {key} has to be a plain number here"));
                    }
                    out.script.push_str(&arg.text);
                }
                _ => {
                    let double = stack.contains(&Inside::Double);
                    if double && inner_shell && !is_inert(&arg.text) {
                        return Err(inner_shell_error(key));
                    }
                    let name = format!("GRAY_ARG_{key}");
                    if inside == Inside::Double {
                        out.script.push_str(&format!("${{{name}}}"));
                    } else {
                        out.script.push_str(&format!("\"${{{name}}}\""));
                    }
                    set(&mut out.env, name, arg.text);
                }
            }
            continue;
        }

        let mut len = c.len_utf8();
        match (inside, c) {
            (Inside::Single, '\'') => {
                stack.pop();
            }
            (Inside::Single, '"') => inner_quotes += 1,
            (Inside::Single, _) => {}
            (_, '\\') => len += rest[len..].chars().next().map_or(0, char::len_utf8),
            (Inside::Double, '"') => {
                stack.pop();
            }
            (_, '"') => stack.push(Inside::Double),
            (Inside::Backticks, '`') => {
                stack.pop();
            }
            (_, '`') => stack.push(Inside::Backticks),
            (_, '$') if rest.starts_with("$((") => {
                stack.push(Inside::Arithmetic);
                len = 3;
            }
            (Inside::Nothing | Inside::Parens, '(') if rest.starts_with("((") => {
                stack.push(Inside::Arithmetic);
                len = 2;
            }
            (_, '$') if rest.starts_with("$(") => {
                stack.push(Inside::Parens);
                len = 2;
            }
            (_, '$') if rest.starts_with("${") => {
                stack.push(Inside::Braces);
                len = 2;
            }
            (Inside::Braces, '}') => {
                stack.pop();
            }
            (Inside::Double, _) => {}
            (_, '\'') => {
                stack.push(Inside::Single);
                inner_quotes = 0;
            }
            (Inside::Arithmetic, ')') if rest.starts_with("))") => {
                stack.pop();
                len = 2;
            }
            (_, '(') => stack.push(Inside::Parens),
            (Inside::Parens, ')') => {
                stack.pop();
            }
            (Inside::Nothing | Inside::Parens, '#')
                if template[..at]
                    .chars()
                    .next_back()
                    .is_none_or(|p| p.is_whitespace() || p == ';') =>
            {
                len = rest.find('\n').unwrap_or(rest.len());
            }
            (_, '<') if rest.starts_with("<<<") => len = 3,
            (Inside::Nothing | Inside::Parens, '<') if rest.starts_with("<<") => {
                let (heredoc, read) = Heredoc::announced(rest);
                heredocs.push(heredoc);
                len = read;
            }
            (Inside::Nothing | Inside::Parens, '\n') if !heredocs.is_empty() => {
                out.script.push('\n');
                at += 1;
                for heredoc in heredocs.drain(..) {
                    at += heredoc.fill(&template[at..], inner_shell, &lookup, &mut out)?;
                }
                continue;
            }
            _ => {}
        }
        out.script.push_str(&rest[..len]);
        at += len;
    }
    Ok(out)
}

/// `<<EOF`: lines of text up to the delimiter, in which quotes mean nothing.
struct Heredoc {
    delimiter: String,
    strip_tabs: bool,
    /// `<<'EOF'`: nothing in the text is expanded.
    literal: bool,
}

impl Heredoc {
    /// `s` starts at the `<<`. Returns how much of it the announcement takes.
    fn announced(s: &str) -> (Self, usize) {
        let strip_tabs = s[2..].starts_with('-');
        let tail = &s[2 + usize::from(strip_tabs)..];
        let word = tail.trim_start_matches([' ', '\t']);
        let end = word
            .find(|c: char| c.is_whitespace() || ";|&<>()".contains(c))
            .unwrap_or(word.len());
        let quote = ['\'', '"', '\\'];
        let heredoc = Self {
            delimiter: word[..end].replace(quote, ""),
            strip_tabs,
            literal: word[..end].contains(quote),
        };
        (heredoc, s.len() - word.len() + end)
    }

    /// Fill the text at the start of `s` and return its length. A hole holds
    /// JSON, as before; JSON has no line break, so it can't end the text.
    fn fill(
        &self,
        s: &str,
        inner_shell: bool,
        lookup: impl Fn(&str) -> Option<Arg>,
        out: &mut Filled,
    ) -> Result<usize, String> {
        let mut read = 0;
        for line in s.split_inclusive('\n') {
            read += line.len();
            let text = line.trim_end_matches('\n');
            let text = if self.strip_tabs {
                text.trim_start_matches('\t')
            } else {
                text
            };
            let mut rest = line;
            while let Some(i) = rest.find("{args.") {
                out.script.push_str(&rest[..i]);
                rest = &rest[i..];
                let Some((key, len)) = hole(rest) else {
                    out.script.push_str("{args.");
                    rest = &rest[6..];
                    continue;
                };
                rest = &rest[len..];
                let arg = lookup(key).unwrap_or_else(missing);
                if arg.scalar || is_inert(&arg.text) || self.literal && !inner_shell {
                    out.script.push_str(&arg.json);
                } else if inner_shell || line.contains("$((") || line.contains("${") {
                    return Err(format!(
                        "not run: {key} has characters that a shell reading this tool's \
                         \"run\" text would act on"
                    ));
                } else {
                    let name = format!("GRAY_JSON_TEXT_{key}");
                    out.script.push_str(&format!("${{{name}}}"));
                    set(&mut out.env, name, arg.json);
                }
            }
            out.script.push_str(rest);
            if text == self.delimiter {
                break;
            }
        }
        Ok(read)
    }
}

fn set(env: &mut Vec<(String, String)>, name: String, value: String) {
    if !env.iter().any(|(n, _)| *n == name) {
        env.push((name, value));
    }
}

fn fill_cmd(template: &str, lookup: impl Fn(&str) -> Option<Arg>) -> Result<Filled, String> {
    let mut out = Filled::default();
    let inner_shell = has_inner_shell(template);
    let mut quoted = false;
    let mut at = 0;
    while let Some(c) = template[at..].chars().next() {
        let rest = &template[at..];
        if let Some((key, len)) = hole(rest) {
            at += len;
            let arg = lookup(key).unwrap_or_else(missing);
            if arg.scalar {
                out.script.push_str(&arg.json);
                continue;
            }
            if arg.text.contains(['"', '%']) {
                return Err(format!(
                    "not run: {key} contains a double quote or a percent sign, which the \
                     Windows command line can't take safely"
                ));
            }
            if quoted && inner_shell && !is_inert(&arg.text) {
                return Err(inner_shell_error(key));
            }
            // The JSON form, as before, less its quotes where the template
            // has its own: a second pair would end them.
            if quoted {
                out.script.push_str(arg.json.trim_matches('"'));
            } else {
                out.script.push_str(&arg.json);
            }
            continue;
        }
        let mut len = c.len_utf8();
        match c {
            '"' => quoted = !quoted,
            '^' if !quoted => len += rest[len..].chars().next().map_or(0, char::len_utf8),
            _ => {}
        }
        out.script.push_str(&rest[..len]);
        at += len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(s: &str) -> Arg {
        let mut json = String::from("\"");
        for c in s.chars() {
            match c {
                '"' | '\\' => json.extend(['\\', c]),
                '\n' => json.push_str("\\n"),
                c => json.push(c),
            }
        }
        json.push('"');
        Arg {
            text: s.into(),
            json,
            scalar: false,
        }
    }

    fn fill_x(template: &str, shell: Shell, x: &str) -> Result<Filled, String> {
        fill(template, shell, |k| match k {
            "x" => Some(string(x)),
            "n" => Some(Arg {
                text: "3".into(),
                json: "3".into(),
                scalar: true,
            }),
            "list" => Some(Arg {
                text: "[1,\"a b\"]".into(),
                json: "[1,\"a b\"]".into(),
                scalar: false,
            }),
            _ => None,
        })
    }

    #[cfg(unix)]
    fn run_in(sh: &str, template: &str, x: &str) -> Result<String, String> {
        let f = fill_x(template, Shell::Sh, x)?;
        let out = std::process::Command::new(sh)
            .args(["-c", &f.script])
            .envs(f.env)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg(unix)]
    #[track_caller]
    fn prints(template: &str, x: &str, want: &str) {
        for sh in ["sh", "bash"] {
            assert_eq!(run_in(sh, template, x).unwrap(), want, "{sh}: {template}");
        }
    }

    /// Whatever the hole's surroundings, an argument never runs.
    #[cfg(unix)]
    #[test]
    fn no_argument_runs_as_a_command() {
        let flag = std::env::temp_dir().join(format!("gray-dyn-ran-{}", std::process::id()));
        let touch = format!("touch {}", flag.display());
        let values = [
            format!("$({touch})"),
            format!("`{touch}`"),
            format!("; {touch} ;"),
            format!("\n{touch}\n"),
            format!("\"; {touch}; \""),
            format!("'; {touch}; '"),
            format!("\\\"; {touch}; #"),
            format!("\\$({touch})"),
            format!("a[$({touch})]"),
            format!("\nEOF\n{touch}\n"),
            format!("}}; {touch}; {{"),
            format!("& {touch} &"),
        ];
        let templates = [
            "echo {args.x}",
            "echo a{args.x}b",
            "echo \"{args.x}\"",
            "echo '{args.x}'",
            "echo '{\"q\": {args.x}}'",
            "echo \"$(echo {args.x})\"",
            "echo \"$(echo \"{args.x}\")\"",
            "echo `echo {args.x}`",
            "echo \"`echo {args.x}`\"",
            "echo ${NOPE:-{args.x}}",
            "echo \"${NOPE:-{args.x}}\"",
            "echo $(({args.x} + 1))",
            "echo $(((1 + {args.x}) * 2))",
            "echo \"$(( {args.x} ))\"",
            "(( {args.x} > 1 ))",
            "[[ {args.x} -eq 1 ]]",
            "cat <<EOF\nit's {args.x}\nEOF\necho {args.x}",
            "cat <<EOF\n$(( {args.x} ))\nEOF",
            "cat <<'EOF'\nit's {args.x}\nEOF\necho {args.x}",
            "cat <<-\"EOF\"\n\t{args.x}\n\tEOF\necho '{args.x}'",
            "sh <<'EOF'\necho {args.x}\nEOF",
            "bash <<EOF\necho '{args.x}'\nEOF",
            "echo it\\'s {args.x}",
            "echo hi # don't\necho {args.x}",
            "sh -c \"echo {args.x}\"",
            "sh -c 'echo {args.x}'",
            "sh -c 'echo \"{args.x}\"'",
            "sh -c 'echo '\\''{args.x}'\\'' '",
            "eval \"echo {args.x}\"",
            "/bin/bash -c \"echo '{args.x}'\"",
        ];
        for sh in ["sh", "bash"] {
            for t in templates {
                for v in &values {
                    let _ = run_in(sh, t, v);
                    assert!(!flag.exists(), "{sh} ran it: {t} with {v:?}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn values_arrive_as_they_are() {
        let x = "a  b \"c\" $HOME `d` it's \\ *";
        prints("printf %s {args.x}", x, x);
        prints("printf %s \"{args.x}\"", x, x);
        prints("printf '%s|' \"<{args.x}>\" {args.n}", "a b", "<a b>|3|");
        prints("printf %s \"$(printf %s {args.x})\"", x, x);
        prints("printf '%s|' {args.gone} {args.n}", x, "|3|");
        prints("printf %s {args.list}", x, "[1,\"a b\"]");
        prints("echo $(({args.n} + 1))", x, "4\n");
        prints(
            "printf %s '{\"q\": {args.x}}'",
            "a \"b\"",
            "{\"q\": \"a \\\"b\\\"\"}",
        );
        prints("printf %s '{args.x}'", "it's $5", "\"it\\u0027s \\u00245\"");
        prints("cat <<EOF\nit's {args.x}\nEOF", "a $b", "it's \"a $b\"\n");
        prints("cat <<'EOF'\nit's {args.x}\nEOF", "a $b", "it's \"a $b\"\n");
        prints("echo {args.", x, "{args.\n");
    }

    #[cfg(unix)]
    #[test]
    fn inner_shells_take_plain_values_or_say_why() {
        prints("sh -c \"echo {args.x}\"", "a/b-1.txt", "a/b-1.txt\n");
        prints("sh -c 'echo {args.x}'", "a; b", "a; b\n");
        for t in ["ssh h \"ls {args.x}\"", "sh -c 'ls \"{args.x}\"'"] {
            let e = fill_x(t, Shell::Sh, "a; b").unwrap_err();
            assert!(e.contains("single quotes"), "{e}");
        }
        // A bare argument is the command on purpose: that's what it's for.
        prints("sh -c {args.x}", "echo hi", "hi\n");
    }

    #[test]
    fn cmd_keeps_text_inside_quotes() {
        let ok = |t: &str, x: &str| fill_x(t, Shell::Cmd, x).unwrap().script;
        assert_eq!(ok("echo {args.x}", "a & b"), "echo \"a & b\"");
        assert_eq!(ok("echo \"<{args.x}>\"", "a & b"), "echo \"<a & b>\"");
        assert_eq!(ok("echo ^\" {args.x}", "a & b"), "echo ^\" \"a & b\"");
        assert_eq!(ok("dir {args.x} {args.n}", "C:\\a"), "dir \"C:\\\\a\" 3");
        assert_eq!(ok("echo {args.gone}", ""), "echo \"\"");
        for bad in ["a\" & calc & \"", "%PATH%"] {
            assert!(fill_x("echo {args.x}", Shell::Cmd, bad).is_err());
        }
        assert!(fill_x("powershell -c \"ls {args.x}\"", Shell::Cmd, "a; b").is_err());
    }
}
