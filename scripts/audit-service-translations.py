"""List Services and installed-plugin copy still identical to English, by locale."""
import json
import re
from pathlib import Path

LOCALES = Path(__file__).resolve().parents[1] / 'src/locales'


def entries(tree, prefix):
    for key, value in tree.items():
        name = f'{prefix}.{key}'
        if isinstance(value, dict):
            yield from entries(value, name)
        else:
            yield name, value


def strings(locale):
    tree = json.loads((LOCALES / f'{locale}.json').read_text(encoding='utf-8'))
    return dict(item for section in ('installedPlugins', 'services')
                for item in entries(tree[section], section))


def identical(english, translated):
    for key, value in english.items():
        if key == 'services.magicDocs.title' or not re.search('[a-zA-Z]', re.sub(r'\{\w+\}', '', value)):
            continue  # product name or parameters/punctuation only
        if translated.get(key) == value:
            yield key


if __name__ == '__main__':
    english = strings('en')
    for lang in json.loads((LOCALES / 'languages.json').read_text(encoding='utf-8')):
        if lang['id'] != 'en':
            print(lang['id'], *identical(english, strings(lang['id'])), sep='\t')
