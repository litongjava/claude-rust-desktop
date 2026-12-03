---
name: compaction-rule-printable-width
description: Give the compaction header one full terminal row
metadata:
  type: project
---

## Symptom

At 100 columns the compaction header occupied only 99 cells. The fixed label wrapped onto a second row at 20 columns, and long export paths could leave their first row blank.

## Cause

`print_recorded` reserves the last column when wrapping ordinary text. Passing an entire rule or a path with five leading spaces through that wrapper lets it split at the wrong place.

## Fix

The compaction header owns one physical row. Measure the terminal columns, use 100 when the size probe fails and choose a shorter label on narrow terminals. Print the finished block with `print_recorded_rows`. Supply the export path indentation as the wrapping prefix so the first row contains path text.

The readable history views share `boundary_rows` with the live command. The transcript pager draws its rule at the current width on resize. Clear a row before painting a full-width rule so erase-to-end cannot clear its last cell.

## Verification

`boundary_rows_fit_narrow_and_full_width_and_wrap_paths_with_a_prefix` checks narrow and wide rules and the complete wrapped path. `compaction_rule_resizes_to_one_complete_terminal_row` checks Ctrl+O after a resize.
