import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it } from 'vitest';
import OcrProgressBanner, { ocrBackendLabel } from './OcrProgressBanner';
import { useUIStore } from '../stores/useUIStore';
import type { OcrProgressState } from '../stores/useChatStore';

function progress(overrides: Partial<OcrProgressState> = {}): OcrProgressState {
  return {
    conversationId: 'c1',
    phase: 'ocr_tool',
    stage: 'recognizing',
    current: 2,
    total: 5,
    page: null,
    backend: 'cpu',
    message: 'Local OCR: recognizing text 2/5',
    done: false,
    ...overrides,
  };
}

describe('OcrProgressBanner', () => {
  beforeEach(() => useUIStore.getState().setLanguage('en'));

  it('shows the stage, count, backend badge and filled progress bar', () => {
    render(<OcrProgressBanner progress={progress()} />);
    expect(screen.getByText('Local OCR')).toBeInTheDocument();
    expect(screen.getByText('Recognizing text')).toBeInTheDocument();
    expect(screen.getByText('2/5')).toBeInTheDocument();
    expect(screen.getByTestId('ocr-backend')).toHaveTextContent('CPU');
    expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '40');
    expect(screen.getByText('Local OCR: recognizing text 2/5')).toBeInTheDocument();
  });

  it('uses the selected language and hides the bar before counts exist', () => {
    useUIStore.getState().setLanguage('zh');
    render(<OcrProgressBanner progress={progress({ stage: 'detecting', total: 0 })} />);
    expect(screen.getByText('本地 OCR')).toBeInTheDocument();
    expect(screen.getByText('正在检测文字')).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
  });

  it('labels every supported accelerator backend', () => {
    expect(ocrBackendLabel('cpu')).toBe('CPU');
    expect(ocrBackendLabel('directml')).toBe('DirectML');
    expect(ocrBackendLabel('cuda')).toBe('CUDA');
    expect(ocrBackendLabel('openvino-npu')).toBe('OpenVINO NPU');
    expect(ocrBackendLabel('openvino-gpu')).toBe('OpenVINO GPU');
    expect(ocrBackendLabel('qnn')).toBe('QNN');
    expect(ocrBackendLabel(null)).toBe('');
  });

  it('renders nothing for a missing or finished state', () => {
    const { container } = render(<OcrProgressBanner progress={null} />);
    expect(container).toBeEmptyDOMElement();
    render(<OcrProgressBanner progress={progress({ done: true })} />);
    expect(screen.queryByTestId('ocr-progress-banner')).not.toBeInTheDocument();
  });

  it('falls back to the raw stage code when it has no translation', () => {
    render(<OcrProgressBanner progress={progress({ stage: 'scanning' })} />);
    expect(screen.getByText('scanning')).toBeInTheDocument();
  });
});
