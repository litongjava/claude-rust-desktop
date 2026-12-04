import { describe, expect, it } from 'vitest';
import { appendPdfManifestsToMessage } from './pdfManifest';

describe('appendPdfManifestsToMessage', () => {
  it('returns the original text unchanged when no uploaded PDFs are present', () => {
    expect(appendPdfManifestsToMessage('hello', [{ fileName: 'notes.txt', mimeType: 'text/plain' }]))
      .toBe('hello');
  });

  it('appends the pre-scanned PDF manifest summary to the outgoing message', () => {
    const out = appendPdfManifestsToMessage('请帮我总结这份政策文件', [
      {
        fileName: 'policy.pdf',
        mimeType: 'application/pdf',
        storedPath: 'C:/data/uploads/abc.pdf',
        pdfManifest: {
          totalPages: 35,
          fileSize: 12_215_000,
          textLayerPages: [27, 28, 29],
          scannedPages: [1, 2, 3],
          rotatedPages: [1, 2],
          largePages: [27],
          sha256: 'deadbeef',
          summary: 'Attached PDF manifest: policy.pdf (11.65 MiB, 35 pages)\n- Read path: C:/data/uploads/abc.pdf',
        },
      },
    ]);
    expect(out).toContain('请帮我总结这份政策文件');
    expect(out).toContain('Attached PDF manifest: policy.pdf (11.65 MiB, 35 pages)');
    expect(out).toContain('Read path: C:/data/uploads/abc.pdf');
  });

  it('falls back to a path-reference hint when storedPath is present without a manifest', () => {
    const out = appendPdfManifestsToMessage('', [
      {
        fileName: 'scan.pdf',
        mimeType: 'application/pdf',
        storedPath: 'C:/data/uploads/id-1.pdf',
      },
    ]);
    expect(out).toContain('Read(file_path="C:/data/uploads/id-1.pdf", pages="1-5")');
  });

  it('appends a zero-copy local Read reference for non-PDF local files picked via native dialog', () => {
    const out = appendPdfManifestsToMessage('帮我看下这份日志', [
      {
        fileId: 'local:123',
        fileName: 'server.log',
        fileType: 'text',
        mimeType: 'text/plain',
        storedPath: 'D:/logs/server.log',
      },
    ]);
    expect(out).toContain('Attached local file: server.log');
    expect(out).toContain('Read(file_path="D:/logs/server.log")');
  });
});
