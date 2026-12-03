---
name: config-panel-setting-key-search
description: A /config setting's storage key is not automatically searchable in the picker or recognized by the slash command.
---

## Symptom
`dcl config set assistant_name` worked, but typing `assistant_name` in the `/config` search box did not find the Assistant name row, and `/config assistant_name` reported an unknown setting.

## Cause
The original picker matched only the visible title and detail. Putting `(assistant_name)` in the title made the key searchable, but displayed it too. Separately, the text settings menu recognized only `assistant-name`.

## Fix
Keep the row label `Assistant name`. The Config panel passes each row’s dispatch key to the picker as a search alias in the same order as the visible entries. Other panels still search their titles and details. The slash command maps the original hyphenated spelling to the shared key without changing the supplied name.

## Verification
`search_alias_selects_the_entry_without_changing_its_label` covered filtering and rendering; `assistant_name_quick_and_menu_forms_share_the_saved_name` covered both command spellings. In an isolated macOS terminal, `/usr/local/bin/dcl` showed `Assistant name` without a suffix before and after filtering by `assistant_name`. Editing the row, reading and setting the name with the slash command, clearing it, and reopening the panel all passed. A local model fixture observed the effective name on each next request in the same session.
