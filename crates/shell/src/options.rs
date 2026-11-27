//! Reading a wrapper's options with getopts, stopping at the first operand like GNU getopt's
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

/// The options read, and where the operands start in the words read.
pub(crate) struct Read {
    matches: Matches,
    pub operands: usize,
}

impl Read {
    /// Whether the option named `name` (its short or long name) was given.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.matches.opt_present(name)
    }

    /// The last value given for `name`: later options override earlier ones.
    pub(crate) fn value(&self, name: &str) -> Option<String> {
        self.matches.opt_strs(name).pop()
    }
}

/// Reads `spec`'s options from `args` (the words after the wrapper's name). `None` for an
/// option not in `spec` or a missing value.
pub(crate) fn read(spec: &[Opt], args: &[String]) -> Option<Read> {
    let mut options = Options::new();
    options.parsing_style(ParsingStyle::StopAtFirstFree);
    for opt in spec {
        if opt.takes_value {
            options.optmulti(opt.short, opt.long, "", "");
        } else {
            options.optflagmulti(opt.short, opt.long, "");
        }
    }
    let matches = options.parse(args).ok()?;

    Some(Read {
        operands: args.len() - matches.free.len(),
        matches,
    })
}
