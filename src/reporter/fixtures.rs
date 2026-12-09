//! `--fixtures` listing, in pytest's layout.

use owo_colors::OwoColorize;

use super::TerminalReporter;
use super::format::center_banner;
use crate::protocol::FixtureInfo;

impl TerminalReporter {
    /// Print fixtures grouped by defining module, built-ins first. Fixtures whose name starts
    /// with `_` and docstrings past the first paragraph show only with `-v`.
    pub fn print_fixtures(&self, fixtures: &[FixtureInfo]) {
        let mut sorted: Vec<&FixtureInfo> = fixtures.iter().collect();
        sorted.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));

        let mut current_module: Option<&str> = None;
        for fx in sorted {
            if !fx.builtin && current_module != Some(fx.module.as_str()) {
                println!();
                println!(
                    "{}",
                    center_banner(&format!("fixtures defined from {}", fx.module), '-', 80)
                );
                current_module = Some(fx.module.as_str());
            }
            if self.verbose == 0 && fx.name.starts_with('_') {
                continue;
            }
            let scope = if fx.scope == "function" {
                String::new()
            } else {
                format!(" [{} scope]", fx.scope)
            };
            let location = if fx.location.is_empty() {
                "kyto built-in".to_string()
            } else {
                fx.location.clone()
            };
            if self.use_color {
                println!(
                    "{}{} -- {}",
                    fx.name.green(),
                    scope.cyan(),
                    location.yellow()
                );
            } else {
                println!("{}{scope} -- {location}", fx.name);
            }
            let doc = fx.doc.trim_end();
            if doc.is_empty() {
                let msg = "    no docstring available";
                if self.use_color {
                    println!("{}", msg.red());
                } else {
                    println!("{msg}");
                }
            } else {
                let shown = if self.verbose == 0 {
                    doc.split("\n\n").next().unwrap_or(doc)
                } else {
                    doc
                };
                for line in shown.lines() {
                    println!("    {line}");
                }
            }
            println!();
        }
    }
}

fn sort_key(fx: &FixtureInfo) -> (usize, &str, &str, &str) {
    let module = if fx.builtin { "" } else { fx.module.as_str() };
    (
        fx.baseid.len(),
        module,
        fx.location.as_str(),
        fx.name.as_str(),
    )
}
