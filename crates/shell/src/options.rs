//! Wrapper option tables, read with getopts stopping at the first operand like GNU getopt's
//! `+` mode, which is how `timeout`, `nice` and `stdbuf` read theirs.

use getopts::{Matches, Options, ParsingStyle};

/// One option a wrapper accepts. Either name may be empty.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Opt {
    short: &'static str,
    long: &'static str,
    takes_value: bool,
}

impl Opt {
    pub(crate) const fn flag(short: &'static str, long: &'static str) -> Opt {
        Opt {
            short,
            long,
            takes_value: false,
        }
    }

    pub(crate) const fn value(short: &'static str, long: &'static str) -> Opt {
        Opt {
            short,
            long,
            takes_value: true,
        }
    }
}

/// The options a wrapper accepts.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec(pub &'static [Opt]);

impl Spec {
    /// Reads options from `args` (the words after the wrapper's name); the operands left are
    /// in `free`. `None` for an option not in the table or a missing value.
    pub(crate) fn parse(&self, args: &[String]) -> Option<Matches> {
        let mut options = Options::new();
        options.parsing_style(ParsingStyle::StopAtFirstFree);
        for opt in self.0 {
            if opt.takes_value {
                options.optmulti(opt.short, opt.long, "", "");
            } else {
                options.optflagmulti(opt.short, opt.long, "");
            }
        }

        options.parse(args).ok()
    }
}
