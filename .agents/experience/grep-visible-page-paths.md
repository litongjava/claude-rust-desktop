---
name: grep-visible-page-paths
description: When attaching file-specific hints to Grep, use the files on the returned page, not all hits or filenames parsed from rendered context.
---

**Symptom:** A hint can name the wrong area when a paginated Grep result starts with a context line and line numbers are off.

**Cause:** Grep renders that line as `file-text`. A hyphen can belong to the filename, and the page need not contain a matching line that disambiguates it. The search's full hit list also includes files outside the page.

**Fix:** Keep each file attached to its lines until pagination. Use the resulting page's `files` metadata for hints, leaving `content` as the display text.

**Verification:** `tools::search::tests::grep_reports_only_files_in_the_visible_context_page` selects a one-line context page across two files. It checks that `pre-1-name.rs-before` retains exactly `pre-1-name.rs` as its source.
