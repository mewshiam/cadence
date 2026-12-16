//! Join greetings: a message of the operator's own or one of the built-in presets,
//! sent privately to a client who enters the server.

use rand::seq::SliceRandom;

/// Built-in greetings; `{name}` is replaced by the client's nickname.
pub const PRESETS: &[&str] = &[
    "Welcome, {name}!",
    "Hey {name}, good to see you!",
    "Hello {name}! Enjoy the music.",
    "{name} joined the channel. Turn it up!",
    "Greetings, {name}.",
];

/// A template equal to this picks a different preset for every join.
pub const RANDOM: &str = "random";

/// The greeting for `name`, or `None` when the template is blank (greetings are off).
pub fn render(template: &str, name: &str) -> Option<String> {
    let template = template.trim();
    if template.is_empty() {
        return None;
    }
    let chosen = if template.eq_ignore_ascii_case(RANDOM) {
        *PRESETS.choose(&mut rand::thread_rng())?
    } else {
        template
    };
    Some(chosen.replace("{name}", name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_custom_template_names_the_client() {
        assert_eq!(
            render("Welcome to the music corner, {name}!", "Ann"),
            Some("Welcome to the music corner, Ann!".into())
        );
        assert_eq!(render("Hello!", "Ann"), Some("Hello!".into()));
    }

    #[test]
    fn a_blank_template_greets_nobody() {
        assert_eq!(render("", "Ann"), None);
        assert_eq!(render("   ", "Ann"), None);
    }

    #[test]
    fn the_random_template_always_names_the_client() {
        for _ in 0..50 {
            let greeting = render("Random", "Ann").expect("a preset");
            let named: Vec<String> = PRESETS
                .iter()
                .map(|preset| preset.replace("{name}", "Ann"))
                .collect();
            assert!(named.contains(&greeting), "{greeting}");
        }
    }
}
