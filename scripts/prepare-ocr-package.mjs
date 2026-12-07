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
// Optional extras are copied when present and never required:
//   PP-LCNet_x1_0_doc_ori.onnx, PP-LCNet_x0_25_textline_ori.onnx,
//   ch_ppocr_mobile_v2.0_cls.onnx (models/)
//   DirectML.dll, onnxruntime_providers_{cuda,directml,openvino,qnn}.dll (runtime/)
// The result is `ocr-package/{models,runtime}` next to this repository root.
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gunzipSync } from 'node:zlib';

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

// Optional models and provider runtimes. They are copied as-is when the source
// directory contains them, so a CPU-only package stays byte-identical.
// PDFium is handled separately with offline archive-proof validation below.
const optional = new Map([
  ['PP-LCNet_x1_0_doc_ori.onnx', 'models'],
  ['PP-LCNet_x0_25_textline_ori.onnx', 'models'],
  ['ch_ppocr_mobile_v2.0_cls.onnx', 'models'],
  ['UVDoc.onnx', 'models'],
  ['PP-DocLayoutV4.onnx', 'models'],
  ['PP-OCRv4_server_seal_det.onnx', 'models'],
  ['PP-OCRv4_mobile_seal_det.onnx', 'models'],
  ['SLANet_plus.onnx', 'models'],
  ['table_structure_dict_ch.txt', 'models'],
  ['PP-FormulaNet_plus-S.onnx', 'models'],
  ['unimernet_tokenizer.json', 'models'],
  ['DirectML.dll', 'runtime'],
  ['onnxruntime_providers_cuda.dll', 'runtime'],
  ['onnxruntime_providers_directml.dll', 'runtime'],
  ['onnxruntime_providers_openvino.dll', 'runtime'],
  ['onnxruntime_providers_qnn.dll', 'runtime'],
]);

// Pinned non-V8 bblanchon/pdfium-binaries release archive (Windows x64).
const PDFIUM_PIN = {
  target: 'win-x64',
  tag: 'chromium/8179',
  archiveName: 'pdfium-win-x64.tgz',
  archiveSha256: '836a77c9053f624839c66010cddea7b675628a36b8831d2330178bb169d241b6',
  libraryName: 'pdfium.dll',
};

const PDF_STAGED_FILES = [
  'pdfium.dll',
  'libpdfium.so',
  'libpdfium.dylib',
  PDFIUM_PIN.archiveName,
];

function extractUniqueTarMemberSha256(tgzBytes, libraryName) {
  const tar = gunzipSync(tgzBytes);
  let offset = 0;
  let matchedSha = null;
  while (offset + 512 <= tar.length) {
    const header = tar.subarray(offset, offset + 512);
    if (header.every((b) => b === 0)) break;
    const rawName = header.subarray(0, 100).toString('utf8').replace(/\0.*$/, '');
    const rawPrefix = header.subarray(345, 500).toString('utf8').replace(/\0.*$/, '');
    const fullName = rawPrefix ? `${rawPrefix}/${rawName}` : rawName;
    const typeFlag = header[156];
    const sizeText = header.subarray(124, 136).toString('ascii').replace(/\0.*$/, '').trim();
    const size = sizeText ? Number.parseInt(sizeText, 8) : 0;
    if (!Number.isFinite(size) || size < 0) {
      throw new Error(`corrupt tar size for ${fullName}`);
    }
    const dataStart = offset + 512;
    const dataEnd = dataStart + size;
    if (dataEnd > tar.length) {
      throw new Error(`truncated tar entry ${fullName}`);
    }
    const isRegularFile = typeFlag === 0 || typeFlag === 0x30; // '\0' or '0'
    if (isRegularFile && basename(fullName).toLowerCase() === libraryName.toLowerCase()) {
      if (matchedSha !== null) {
        throw new Error(`archive ${PDFIUM_PIN.archiveName} contains duplicate ${libraryName} members`);
      }
      matchedSha = createHash('sha256').update(tar.subarray(dataStart, dataEnd)).digest('hex');
    }
    offset = dataStart + Math.ceil(size / 512) * 512;
  }
  if (matchedSha === null) {
    throw new Error(`archive ${PDFIUM_PIN.archiveName} does not contain regular member ${libraryName}`);
  }
  return matchedSha;
}

function cleanStalePdfArtifacts(runtimeDir) {
  for (const name of PDF_STAGED_FILES) {
    const target = join(runtimeDir, name);
    if (existsSync(target)) {
      rmSync(target, { force: true });
    }
  }
}

function walk(directory, found) {
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) walk(path, found);
    else if (
      (required.has(entry.name) ||
        optional.has(entry.name) ||
        entry.name === PDFIUM_PIN.libraryName ||
        entry.name === PDFIUM_PIN.archiveName) &&
      !found.has(entry.name)
    ) {
      found.set(entry.name, path);
    }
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

for (const [name, directory] of optional) {
  const source = found.get(name);
  if (!source) continue;
  mkdirSync(join(output, directory), { recursive: true });
  const bytes = statSync(source).size;
  const data = readFileSync(source);
  const digest = createHash('sha256').update(data).digest('hex');
  copyFileSync(source, join(output, directory, name));
  console.log(`${directory}/${name}  ${bytes} bytes  sha256 ${digest}  (optional)`);
}

// Validate optional PDFium pair before copying either; always remove stale
// unverified PDF artifacts from prior staging.
const runtimeDir = join(output, 'runtime');
mkdirSync(runtimeDir, { recursive: true });
const pdfLibSource = found.get(PDFIUM_PIN.libraryName);
const pdfArchiveSource = found.get(PDFIUM_PIN.archiveName);
if (pdfLibSource || pdfArchiveSource) {
  if (!pdfLibSource || !pdfArchiveSource) {
    cleanStalePdfArtifacts(runtimeDir);
    throw new Error(
      `PDFium requires both ${PDFIUM_PIN.libraryName} and its verified proof archive ${PDFIUM_PIN.archiveName} (${PDFIUM_PIN.tag})`
    );
  }
  const archiveBytes = readFileSync(pdfArchiveSource);
  const archiveSha = createHash('sha256').update(archiveBytes).digest('hex');
  if (archiveSha !== PDFIUM_PIN.archiveSha256) {
    cleanStalePdfArtifacts(runtimeDir);
    throw new Error(
      `${PDFIUM_PIN.archiveName} SHA-256 mismatch (expected ${PDFIUM_PIN.archiveSha256}, got ${archiveSha})`
    );
  }
  const memberSha = extractUniqueTarMemberSha256(archiveBytes, PDFIUM_PIN.libraryName);
  const libBytes = readFileSync(pdfLibSource);
  const libSha = createHash('sha256').update(libBytes).digest('hex');
  if (libSha !== memberSha) {
    cleanStalePdfArtifacts(runtimeDir);
    throw new Error(
      `${PDFIUM_PIN.libraryName} SHA-256 (${libSha}) does not match authenticated ${PDFIUM_PIN.archiveName} member (${memberSha})`
    );
  }
  cleanStalePdfArtifacts(runtimeDir);
  copyFileSync(pdfArchiveSource, join(runtimeDir, PDFIUM_PIN.archiveName));
  copyFileSync(pdfLibSource, join(runtimeDir, PDFIUM_PIN.libraryName));
  console.log(
    `runtime/${PDFIUM_PIN.archiveName}  ${archiveBytes.length} bytes  archive_sha256 ${archiveSha}  (${PDFIUM_PIN.tag}, ${PDFIUM_PIN.target})`
  );
  console.log(
    `runtime/${PDFIUM_PIN.libraryName}  ${libBytes.length} bytes  member_sha256 ${libSha}  (verified optional)`
  );
} else {
  cleanStalePdfArtifacts(runtimeDir);
}
console.log(`OCR package ready: ${output}`);
