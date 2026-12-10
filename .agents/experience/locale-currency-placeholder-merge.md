---
name: Preserve currency placeholders during locale generation
description: A translated currency symbol can move inside the marker protecting an amount parameter and stop the missing-key merge.
---

## Symptom

The locale merger rejected the French translations for `${amount}` and `Total credit: ${amount}` with a lost-token error.

## Cause

The translation service moved the dollar sign inside its temporary numeric marker. The output no longer contained the intact marker, so the merger correctly refused to substitute the amount.

## Fix

Supply the affected currency formats in the target dictionaries before rerunning the merge. For a standalone amount, `Intl.NumberFormat(...).formatToParts()` gives the currency position and spacing without translating the placeholder. For a sentence, translate the surrounding words and retain each named parameter. Leave the merger's token checks enabled.

## Verification

The merge completed for the admin pages. Comparing all 190 English keys against each of the 20 registered locales found no blank values or differences in the multiset of `{parameter}` names, including the two amounts in the combined spending limit.
