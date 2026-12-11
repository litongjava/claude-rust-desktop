---
name: UI languages
description: Read when adding desktop or browser UI text, debugging a raw key, or checking translations.
paths: [src/locales, src/hooks/useI18n.ts, src/components/AgentLegacyImport.tsx, src/components/SwarmCollaboration.tsx]
symbols: [useI18n, getTranslations, translate, resolveLanguage, applyDocumentLanguage]
verified_at: b5d0d93fe86fd0d3d903d7a68a62ee2834d908fa
---

## What it does

Desktop and the server-backed browser UI share the same bundled dictionaries; language changes need no server translation service.

## Entry points and flow

`src/locales/languages.ts` resolves browser tags and saved preferences to catalog IDs. `applyDocumentLanguage` sets the document language and direction using the registry. `src/hooks/useI18n.ts` subscribes to the UI store and binds `t` to the active language. `src/locales/index.ts` loads the catalogs and interpolates named parameters.

## Invariants and pitfalls

`translate` falls back first to English and then to the key. Check the dictionary itself with `getTranslations` to distinguish a missing entry from an entry that copies English. Dynamic keys need coverage for the actual values returned by the server (for example `builtin`, not just `detected`). Localize complete sentences; leave imported data, executable names and shortcut chords alone.

## What changes together

New controls, accessible names, placeholders and status messages need keys in every registered locale. When a sentence gains a parameter, update its caller and all catalogs together. Whole technical labels and locale-specific shared spellings are enumerated in `src/locales/translation-exceptions.test-data.ts`; a brand inside a sentence does not exempt the surrounding text.

## Tests

`src/locales/languages.test.ts` checks key and placeholder parity and unintended English copies. The Agent import and Shell Settings component tests render real translated labels for backend reports. `src/components/SwarmCollaboration.language.test.tsx` covers partial translations that a whole-value comparison cannot detect. For browser evidence, switch via the actual Settings → General language picker, not just the store.
