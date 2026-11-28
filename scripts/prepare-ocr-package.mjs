// Assemble the optional local OCR package from already-downloaded artifacts.
//
// Nothing is downloaded here: point `--from` at a directory that contains the
// pinned ONNX files and the ONNX Runtime DLLs. Every artifact is verified
// against its expected size and SHA-256 before it is copied, so a partially
// downloaded or substituted file never reaches a build.
//
//   node scripts/prepare-ocr-package.mjs --from <dir>
//
// Expected layout under <dir> (any extra nesting is fine):
//   PP-OCRv6_det_small.onnx, PP-OCRv6_rec_small.onnx,
//   onnxruntime.dll, onnxruntime_providers_shared.dll
// The result is `ocr-package/{models,runtime}` next to this repository root.
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const args = process.argv.slice(2);
const fromIndex = args.indexOf('--from');
if (fromIndex === -1 || !args[fromIndex + 1]) {
  console.error('usage: node scripts/prepare-ocr-package.mjs --from <directory>');
  process.exit(2);
}
const from = resolve(args[fromIndex + 1]);
const output = join(root, 'ocr-package');

const required = new Map([
  ['PP-OCRv6_det_small.onnx', { bytes: 9_929_594, sha256: '090f04abcd9d9a7498bc4ebf677e4cb9bdce1fe4197ddb7e529f1ef44e1ff94f' }],
  ['PP-OCRv6_rec_small.onnx', { bytes: 21_234_383, sha256: '6f327246b50388f3c176ae304bd95767ea6dc0c9ae92153ef8cbe210b3c14884' }],
  // Microsoft.ML.OnnxRuntime 1.22.0, runtimes/win-x64/native.
  ['onnxruntime.dll', { bytes: 12_418_080, sha256: '579b636403983254346a5c1d80bd28f1519cd1e284cd204f8d4ff41f8d711559' }],
  ['onnxruntime_providers_shared.dll', { bytes: 22_064, sha256: 'ba00ea1ef846c9b909c7854bc56c51051a20f9773b3e1153dda118d4b85d0b93' }],
]);

function walk(directory, found) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) walk(path, found);
    else if (required.has(entry.name) && !found.has(entry.name)) found.set(entry.name, path);
  }
}

if (!existsSync(from)) throw new Error(`source directory not found: ${from}`);
const found = new Map();
walk(from, found);
for (const name of required.keys()) {
  if (!found.has(name)) throw new Error(`missing ${name} under ${from}`);
}

for (const [name, expected] of required) {
  const source = found.get(name);
  const bytes = statSync(source).size;
  const data = await import('node:fs').then(fs => fs.readFileSync(source));
  const digest = createHash('sha256').update(data).digest('hex');
  if (expected && (bytes !== expected.bytes || digest !== expected.sha256)) {
    throw new Error(`${name} does not match the pinned artifact (size ${bytes}, sha256 ${digest})`);
  }
  const directory = name.endsWith('.onnx') ? 'models' : 'runtime';
  mkdirSync(join(output, directory), { recursive: true });
  copyFileSync(source, join(output, directory, name));
  console.log(`${directory}/${name}  ${bytes} bytes  sha256 ${digest}`);
}
console.log(`OCR package ready: ${output}`);
