//! Option tables for commands that run another command, read with getopts stopping at the first
//! operand like GNU getopt's `+` mode, which is how `timeout`, `env` and `sudo` read theirs.

use getopts::{HasArg, Matches, Occur, Options, ParsingStyle};

/// One option a command accepts. Either name may be empty.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Opt {
    short: &'static str,
    long: &'static str,
    value: HasArg,
}

impl Opt {
    pub(crate) const fn flag(short: &'static str, long: &'static str) -> Opt {
        Opt {
            short,
            long,
            value: HasArg::No,
        }
    }

    pub(crate) const fn value(short: &'static str, long: &'static str) -> Opt {
        Opt {
            short,
            long,
            value: HasArg::Yes,
        }
    }

    /// A long option with an optional `=value`, like sudo's `--preserve-env[=list]`. Long only:
    /// getopts would take the next word as a short option's value.
    pub(crate) const fn optional(long: &'static str) -> Opt {
        Opt {
            short: "",
            long,
            value: HasArg::Maybe,
        }
    }
}

/// The options a command accepts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec(pub &'static [Opt]);

impl Spec {
    /// Reads options from `args` (the words after the command's name); the operands left are
    /// in `free`. `None` for an option not in the table or a missing value.
    pub(crate) fn parse(&self, args: &[String]) -> Option<Matches> {
        let mut options = Options::new();
        options.parsing_style(ParsingStyle::StopAtFirstFree);
        for opt in self.0 {
            options.opt(opt.short, opt.long, "", "", opt.value, Occur::Multi);
        }

        options.parse(args).ok()
    }
}
