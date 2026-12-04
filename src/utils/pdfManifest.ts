import type { PdfUploadManifest } from '../api/upload';

export interface UploadedPdfReference {
  fileId?: string;
  fileName: string;
  fileType?: string;
  mimeType?: string;
  storedPath?: string;
  pdfManifest?: PdfUploadManifest;
}

/**
 * Appends compact, path-referenced PDF Document Manifests (and zero-copy local
 * file references picked via Tauri's native OS dialog) to an outgoing chat
 * message so large PDFs and local files can be inspected on demand via `Read`
 * without base64-inlining megabytes of binary data.
 */
export function appendPdfManifestsToMessage(
  userMessageText: string,
  uploadedFiles: UploadedPdfReference[],
): string {
  const sections: string[] = [];
  for (const file of uploadedFiles) {
    if (file.pdfManifest?.summary) {
      sections.push(file.pdfManifest.summary);
    } else if (
      file.storedPath &&
      (file.mimeType === 'application/pdf' || file.fileName.toLowerCase().endsWith('.pdf'))
    ) {
      sections.push(
        `Attached PDF: ${file.fileName}\n- Read path: ${file.storedPath}\n- Use Read(file_path="${file.storedPath}", pages="1-5") to inspect specific pages on demand.`,
      );
    } else if (
      file.storedPath &&
      file.fileId?.startsWith('local:') &&
      file.fileType !== 'image'
    ) {
      sections.push(
        `Attached local file: ${file.fileName}\n- Read path: ${file.storedPath}\n- Use Read(file_path="${file.storedPath}") to inspect this file on demand.`,
      );
    }
  }
  if (sections.length === 0) {
    return userMessageText;
  }
  const manifestBlock = sections.join('\n\n');
  return userMessageText.trim()
    ? `${userMessageText}\n\n${manifestBlock}`
    : manifestBlock;
}
