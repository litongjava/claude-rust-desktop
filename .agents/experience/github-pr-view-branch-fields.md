---
name: GitHub PR view branch fields
description: A PR list can show the right branch metadata even when pr_view and pr_create return empty fields.
---

## Symptom

`pr_list` can report the head and base, but `pr_view` and the follow-up read for `pr_create` return empty branch names and head SHA.

## Cause

The list uses REST objects with `head.ref`, `base.ref`, and `head.sha`. The view uses `gh pr view --json`, which exports flat fields and returns only fields requested on the command line. Testing the REST list alone misses both mismatches.

## Fix

Request `headRefName`, `baseRefName`, and `headRefOid` on the view. Map each flat field and its REST equivalent to the same output key. Use the normalized fields for the create confirmation, not the entire view including the submitted body.

## Verification

`cargo test --locked -p deepseek-code-core --lib tools::github` passed on Linux. `pr_create_returns_only_confirmation_fields_from_gh_view` checks both the fake view's requested fields and the exact create result; `pr_list_reports_the_next_page_and_normalizes_rest_fields` checks the nested REST fields.
