---
name: Preserve placeholders during locale generation
description: Recover a missing-key merge when a translation loses an interpolation marker or returns an empty string.
---

## Symptom

The locale merger rejected the French translations for `${amount}` and `Total credit: ${amount}` with a lost-token error.

The insights merge also stopped on Indonesian `Watch {name}`. Eight Traditional Chinese labels without parameters were saved as empty strings without stopping the merge.

## Cause

The translation service moved the dollar sign inside its temporary numeric marker. The output no longer contained the intact marker, so the merger correctly refused to substitute the amount.

An empty translation also loses any markers. For text without parameters the marker check alone cannot detect an empty result.

## Fix

Supply the affected currency formats in the target dictionaries before rerunning the merge. For a standalone amount, `Intl.NumberFormat(...).formatToParts()` gives the currency position and spacing without translating the placeholder. For a sentence, translate the surrounding words and retain each named parameter. Leave the merger's token checks enabled.

For the empty Indonesian result, supplying `Pantau {name}` for just that key let the merger resume with the remaining 109 keys. Check all new values for blanks as well as parameter parity, and fill any blanks in the target language.

## Verification

The merge completed for the admin pages. Comparing all 190 English keys against each of the 20 registered locales found no blank values or differences in the multiset of `{parameter}` names, including the two amounts in the combined spending limit.

The same comparison passed for all 110 insights keys in all 20 registered locales after filling the eight Traditional Chinese values.

For the IM panel, the service returned an empty Traditional Chinese translation for the pairing approval label containing `{name}`. Supplying the approval, rejection and error-detail templates before retrying let the merger finish; all 80 new values in all 20 catalogs retained their parameters. This check does not catch mistranslated product names: the French output translated Lark Bridge as a physical bridge. Check platform labels against the product names separately.

For the remaining admin pages, the merger completed with 10 empty Traditional Chinese values and five empty Latin American Spanish values. Validate every catalog, not just `zh-TW`. After filling the gaps, all 119 new keys across the 20 catalogs were nonempty and matched the English parameters. A separate check found mixed English and Spanish sentences in `es-419` that placeholder checks could not detect.
