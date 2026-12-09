---
name: e-ink-diff-context-foreground
description: Unchanged lines in a completed CLI diff need the terminal foreground even for syntax tokens and wrapped continuations.
---

## Symptom
With `Color scheme = e-ink`, unchanged source in an expanded edit could still use the dark theme's near-white text on a light terminal. Long context lines in the default layout could instead take the line number's gray.

## Cause
Context bodies used the generic body palette, and syntax highlighting could override the foreground again. The default pager also rendered a wrapped row using only its first span, which for a diff is the line number.

## Fix
Mark completed diff context separately. In e-ink mode render its body with SGR 39 instead of theme or syntax colors, and preserve its spans across wrapping. Leave the gutter, changed rows and approval preview alone.

## Verification
`cargo test --locked -p deepseek-code-cli --bin dcl -- e_ink_diff_context` selects the six-theme renderer comparison and the narrow-pager test for both tool layouts. They check the body separately from the gutter and changed rows.
