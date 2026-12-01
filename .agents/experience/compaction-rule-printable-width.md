---
name: compaction-rule-printable-width
description: Interactive rule lines must use terminal columns minus one because print_recorded wraps there
metadata:
  type: project
---

## Symptom

A compaction header built at the raw terminal width (`"─".repeat(terminal::size().0)`) wrapped
into a second one-character row in the interactive transcript.

## Cause

`crate::terminal::print_recorded` wraps local UI output with `width = size().0 - 1`. The markdown
wrapper breaks an otherwise unbreakable run when the next cell would exceed that printable width,
so a line of exactly `columns` cells becomes `columns - 1` plus one cell.

## Fix

Build interactive header rules at the printable width (`rule_width()` = columns - 1) while keeping
`rule_line(width)` as the pure, unit-tested centering function. The 100-column fallback is used in
full when there is no terminal, because `command_eprintln!` falls back to plain `eprintln!` there.

## Why

The recorder owns row accounting for mouse selection and redraws; emitting a full-width rule
through it creates a phantom row and corrupts the viewport.

## How to apply

When printing a horizontal rule via `command_eprintln!`/`print_recorded`, derive the width from the
same printable area the recorder uses (terminal columns minus one), not from the raw terminal size.

## Verification

`rule_line_centres_the_label_in_the_requested_width` checks exact 40- and 100-column output;
`compact_output_orders_rule_notice_path_blank_line_and_summary` checks the complete `/compact`
block.
