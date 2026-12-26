//! `svelte/system` — bookkeeping rule of eslint-plugin-svelte.
//! ⭐ Recommended
//!
//! Vendor uses it to track comment directives and `ignoreWarnings`, and it does
//! not check components. This rule exists so the vendor rule name can be
//! enabled or disabled in a config.

use crate::linter::{LintContext, Rule};

pub struct System;

impl Rule for System {
    fn name(&self) -> &'static str {
        "svelte/system"
    }
    fn is_recommended(&self) -> bool {
        true
    }

    fn run<'a>(&self, _ctx: &mut LintContext<'a>) {
        // Directive suppression happens in `linter::filter_suppressed`.
    }
}
