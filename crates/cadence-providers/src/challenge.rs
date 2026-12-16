//! Solving YouTube's stream URL challenges by running the player's own JavaScript in boa.
//!
//! Some InnerTube clients hand out stream URLs whose `signatureCipher` has to be decoded, or
//! whose `n` parameter has to be transformed before YouTube serves the file at full speed.
//! Both steps are small functions in the player script (`base.js`): a function that shuffles
//! a string with the help of an object of array operations. This module cuts those functions
//! out of the script, together with the object they use, and runs them in boa.
//!
//! The layout of the script changes without notice. When the functions are not there, or not
//! in the shape this module knows, the solver says so and the provider tries another stream
//! or client instead of returning a URL that would be rejected.

use std::sync::OnceLock;

use boa_engine::{js_string, Context, JsValue, Source};
use regex::Regex;

/// The player script, with the two challenge functions when it contains them.
pub struct Solver {
    context: Context,
}

/// Parameters of a `signatureCipher` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cipher {
    pub url: String,
    pub sp: String,
    pub s: String,
}

fn function_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // `function name(a){`, `name:function(a){` and `name=function(a){`
    RE.get_or_init(|| Regex::new(r#"(?:function\s+([\w$]+)|([\w$]+)\s*:\s*function|([\w$]+)\s*=\s*function)\s*\(\s*([\w$]*)\s*\)\s*\{"#).expect("valid regex"))
}

fn object_call_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?P<object>[\w$]+)\.[\w$]+\("#).expect("valid regex"))
}

fn n_call_pattern() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // `...get("n")... NAME(` : the function the n value is passed through.
    RE.get_or_init(|| Regex::new(r#"\.get\("n"\)[^;]{0,160}?\b([\w$]+)\("#).expect("valid regex"))
}

/// Name and body (between the braces) of every function in the script.
fn functions(js: &str) -> Vec<(Option<String>, String, String)> {
    let mut found = Vec::new();
    for captures in function_pattern().captures_iter(js) {
        let name = captures
            .get(1)
            .or_else(|| captures.get(2))
            .or_else(|| captures.get(3))
            .map(|m| m.as_str().to_string());
        let parameters = captures
            .get(4)
            .map(|m| m.as_str().to_string())
            .unwrap_or_default();
        let body_start = captures.get(0).unwrap().end();
        if let Some(body) = balanced_block(js, body_start) {
            found.push((name, parameters, body));
        }
    }
    found
}

/// The text between the braces that open at `start`, ignoring braces inside strings.
fn balanced_block(js: &str, start: usize) -> Option<String> {
    let bytes = js.as_bytes();
    // The caller points just past the opening brace.
    let mut depth = 1usize;
    let mut index = start;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let ch = bytes[index];
        if let Some(active) = quote {
            if ch == b'\\' {
                index += 2;
                continue;
            }
            if ch == active {
                quote = None;
            }
        } else {
            match ch {
                b'"' | b'\'' | b'`' => quote = Some(ch),
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(js[start..index].to_string());
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    None
}

/// Names of the player's own objects a function body calls methods on.
fn helper_objects(body: &str, parameters: &str) -> Vec<String> {
    let skip: Vec<&str> = parameters
        .split(',')
        .chain([
            "Math", "String", "Array", "Object", "Number", "JSON", "Date", "RegExp",
        ])
        .map(str::trim)
        .collect();
    let mut names = Vec::new();
    for captures in object_call_pattern().captures_iter(body) {
        let name = &captures["object"];
        if !skip.contains(&name) && !names.iter().any(|n: &String| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

/// An identifier as a regular expression that matches it literally (`$` is the only
/// character in identifiers that a pattern would read otherwise).
fn literal(name: &str) -> String {
    name.replace('$', "\\$")
}

/// The definition `NAME = {...}` of an object, braces included.
fn object_definition(js: &str, name: &str) -> Option<String> {
    let pattern = Regex::new(&format!(
        r#"(?:^|[^\w$.]){name}\s*=\s*\{{"#,
        name = literal(name)
    ))
    .ok()?;
    let hits: Vec<_> = pattern.find_iter(js).collect();
    // The object with the methods is the definition that contains `function(`.
    for hit in hits.iter().rev() {
        let start = hit.end() - 1;
        let block = balanced_block(js, start + 1)?;
        if block.contains("function") {
            return Some(format!("{name} = {{{block}}};"));
        }
    }
    None
}

/// A runnable program that defines `global_name` as the function whose body is `body`.
fn program(js: &str, body: &str, parameters: &str, global_name: &str) -> Option<String> {
    let mut parts = Vec::new();
    for object in helper_objects(body, parameters) {
        if let Some(definition) = object_definition(js, &object) {
            parts.push(definition);
            continue;
        }
        // The function may copy the object into a local first (`var b = ku; b.ky(a, 3)`).
        let alias = Regex::new(&format!(r"{}\s*=\s*([\w$]+)", literal(&object))).ok()?;
        let mut definition = None;
        for captures in alias.captures_iter(body) {
            if let Some(found) = object_definition(js, &captures[1]) {
                definition = Some(found);
                break;
            }
        }
        // A receiver the function builds itself (`c = []`, `c = new Map`) is a local, not a helper.
        let local = Regex::new(&format!(
            r#"(?:^|[^\w$.])(?:var\s+|let\s+|const\s+)?{}\s*=\s*(?:\[|"|'|new\s)"#,
            literal(&object)
        ))
        .ok()?
        .is_match(body);
        if definition.is_none() && !local {
            return None;
        }
        parts.extend(definition);
    }
    parts.push(format!(
        "var {global_name} = function({parameters}){{{body}}};"
    ));
    Some(parts.join("\n"))
}

/// The signature function: it splits its argument into characters and joins them back after
/// shuffling them.
pub fn signature_program(js: &str) -> Option<String> {
    let (_, parameters, body) = functions(js).into_iter().find(|(_, parameters, body)| {
        let parameter = parameters.split(',').next().unwrap_or("").trim();
        !parameter.is_empty()
            && body.contains(&format!("{parameter}={parameter}.split(\"\")"))
            && body.contains(&format!("return {parameter}.join(\"\")"))
    })?;
    program(js, &body, &parameters, "__signature")
}

/// The n-transform function: the one the player passes the `n` value through.
pub fn n_program(js: &str) -> Option<String> {
    let candidates: Vec<String> = n_call_pattern()
        .captures_iter(js)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect();
    let all = functions(js);
    for name in candidates {
        if let Some((_, parameters, body)) = all.iter().find(|(function, _, body)| {
            function.as_deref() == Some(name.as_str())
                && body.contains(".split(\"\")")
                && body.contains(".join(\"\")")
        }) {
            return program(js, body, parameters, "__n");
        }
    }
    None
}

/// Read `url`, `sp` and `s` out of a `signatureCipher` value.
pub fn parse_cipher(value: &str) -> Option<Cipher> {
    let mut cipher = Cipher {
        url: String::new(),
        sp: String::new(),
        s: String::new(),
    };
    for (key, value) in url::form_urlencoded::parse(value.as_bytes()) {
        match key.as_ref() {
            "url" => cipher.url = value.into_owned(),
            "sp" => cipher.sp = value.into_owned(),
            "s" => cipher.s = value.into_owned(),
            _ => {}
        }
    }
    (!cipher.url.is_empty() && !cipher.s.is_empty()).then_some(cipher)
}

impl Solver {
    /// Compile the challenge functions of a player script. `None` when the script holds
    /// neither of them.
    pub fn new(js: &str) -> Option<Self> {
        let mut source = String::new();
        let signature = signature_program(js);
        if let Some(program) = &signature {
            source.push_str(program);
            source.push('\n');
        }
        let n = n_program(js);
        if let Some(program) = &n {
            source.push_str(program);
            source.push('\n');
        }
        if signature.is_none() && n.is_none() {
            return None;
        }
        let mut context = Context::default();
        // A broken extraction must not hang the bot: bounded loops, bounded recursion.
        context
            .runtime_limits_mut()
            .set_loop_iteration_limit(1_000_000);
        context.runtime_limits_mut().set_recursion_limit(64);
        context.eval(Source::from_bytes(source.as_bytes())).ok()?;
        Some(Self { context })
    }

    /// Whether the script holds a signature function.
    pub fn has_signature(&mut self) -> bool {
        self.context
            .global_object()
            .has_property(js_string!("__signature"), &mut self.context)
            .unwrap_or(false)
    }

    /// Whether the script holds an n-transform function.
    pub fn has_n(&mut self) -> bool {
        self.context
            .global_object()
            .has_property(js_string!("__n"), &mut self.context)
            .unwrap_or(false)
    }

    fn run(&mut self, name: &str, argument: &str) -> Option<String> {
        let function = self
            .context
            .global_object()
            .get(js_string!(name), &mut self.context)
            .ok()?
            .as_callable()?
            .clone();
        let result = function
            .call(
                &JsValue::undefined(),
                &[JsValue::from(js_string!(argument))],
                &mut self.context,
            )
            .ok()?;
        result
            .to_string(&mut self.context)
            .ok()
            .map(|s| s.to_std_string_escaped())
    }

    /// Decode a `signatureCipher` signature.
    pub fn signature(&mut self, cipher: &str) -> Option<String> {
        self.run("__signature", cipher)
    }

    /// Transform an `n` parameter value.
    pub fn n_transform(&mut self, value: &str) -> Option<String> {
        self.run("__n", value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: &str = r#"
var ku={fw:function(a){a.reverse()},kx:function(a,b){a.splice(0,b)},ky:function(a,b){var c=a[0];a[0]=a[b%a.length];a[b%a.length]=c}};
var other=function(a){return a.split("").join("-")};
var sig={Xza:{ku:ku}};
Wxa={something:"with { braces }", run:function(a){return a}};
zXa:function(a){a=a.split("");var b=ku;b.ky(a,3);b.fw(a);var c="{not a brace";b.kx(a,2);return a.join("")}};
qWa=function(a){var b=a.split("");b.reverse();return b.join("")};
var h=a.get("n")&&(h=Iza(b));
Iza=function(a){a=a.split("");var b=a.length,c=[],d=0,e=0,f;for(;e<b;){f=a[e];c[d++]=f;e+=2}return c.join("")};
"#;

    #[test]
    fn the_signature_function_is_cut_out_with_its_helper() {
        let program = signature_program(PLAYER).expect("signature function");
        assert!(program.contains("ku = {"), "{program}");
        assert!(
            program.contains("var __signature = function(a){a=a.split(\"\");var b=ku;"),
            "{program}"
        );
        assert!(
            !program.contains("var __signature = function(a){return a.split"),
            "a string joiner is not the signature function"
        );
    }

    #[test]
    fn the_signature_is_decoded_by_the_javascript_engine() {
        let mut solver = Solver::new(PLAYER).expect("solver");
        assert!(solver.has_signature());
        // "abcdef": swap positions 0 and 3 -> "dbcaef", reverse -> "feacbd", drop the first two -> "acbd".
        assert_eq!(solver.signature("abcdef").as_deref(), Some("acbd"));
    }

    #[test]
    fn the_n_value_is_transformed() {
        let mut solver = Solver::new(PLAYER).expect("solver");
        assert!(solver.has_n());
        // Every other character, starting with the first.
        assert_eq!(solver.n_transform("abcdefgh").as_deref(), Some("aceg"));
        assert_eq!(solver.n_transform("x").as_deref(), Some("x"));
    }

    #[test]
    fn a_script_without_challenges_has_no_solver() {
        assert!(Solver::new("var a=function(b){return b+1};").is_none());
        assert!(signature_program("var a=function(b){return b.split('').join('')}").is_none());
    }

    #[test]
    fn a_missing_helper_object_is_reported() {
        let js = r#"zXa:function(a){a=a.split("");var b=missing;b.ky(a,3);return a.join("")};"#;
        assert!(signature_program(js).is_none());
        assert!(Solver::new(js).is_none());
    }

    #[test]
    fn cipher_values_are_split_into_their_parts() {
        let cipher =
            parse_cipher("s=Qz%3Fu%26s%3D&sp=sig&url=https%3A%2F%2Fexample.com%2Fv%3Fa%3D1")
                .unwrap();
        assert_eq!(cipher.s, "Qz?u&s=");
        assert_eq!(cipher.sp, "sig");
        assert_eq!(cipher.url, "https://example.com/v?a=1");
        assert!(parse_cipher("url=https://example.com/&sp=sig").is_none());
    }
}
