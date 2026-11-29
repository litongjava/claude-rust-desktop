import { beforeEach, describe, expect, it, vi } from 'vitest';
import { applyOcrProgress, createReconnectSystemCallback, createStreamCallbacks } from './createStreamCallbacks';
import { useChatStore } from '../../stores/useChatStore';

vi.mock('../../api', () => ({ getConversation: vi.fn(), getContextSize: vi.fn(), getAttachmentUrl: vi.fn(), compactConversation: vi.fn() }));
vi.mock('../../api/conversations', () => ({ persistMessages: vi.fn() }));
vi.mock('../../pyodideRunner', () => ({ executeCode: vi.fn(), sendCodeResult: vi.fn() }));
vi.mock('../../hooks/useAnalytics', () => ({ trackTokensUsed: vi.fn() }));

function harness(active = true) {
  const ctx: any = {
    conversationId: 'test', streamRequestId: 1, isStreamSessionActive: () => active,
    setMessagesFor: vi.fn(), setMessages: vi.fn(),
    removeStreaming: vi.fn(), clearStreamSession: vi.fn(), messagesBufferRef: { current: new Map() },
    activeRequestCountRef: { current: 1 }, viewingIdRef: { current: 'test' }, abortControllerRef: { current: null },
    setLoading: vi.fn(), setCompactStatus: vi.fn(), setContextInfo: vi.fn(), setTokenUsage: vi.fn(), setActiveTasks: vi.fn(),
    setAskUserDialog: vi.fn(), setToolPermissionDialog: vi.fn(), setPermissionApproval: vi.fn(), setPlanMode: vi.fn(), setConversationTitle: vi.fn(),
  };
  return { callbacks: createStreamCallbacks(ctx), context: ctx };
}

const frame = {
  type: 'ocr_progress',
  phase: 'auto_image',
  stage: 'recognizing',
  current: 2,
  total: 5,
  page: null,
  backend: 'directml',
  message: 'Local OCR image 1/2: recognizing text 2/5',
  done: false,
};

describe('OCR progress', () => {
  beforeEach(() => useChatStore.getState().setOcrProgress(null));

  it.each(['onSystemEvents', 'onSystemEventsLight'] as const)('%s stores the latest frame for its conversation', callback => {
    const { callbacks } = harness();
    callbacks[callback]('ocr_progress', frame.message, frame);
    expect(useChatStore.getState().ocrProgress).toEqual({
      conversationId: 'test',
      phase: 'auto_image',
      stage: 'recognizing',
      current: 2,
      total: 5,
      page: null,
      backend: 'directml',
      message: frame.message,
      done: false,
    });
  });

  it.each(['onSystemEvents', 'onSystemEventsLight'] as const)('%s clears the banner on the terminal frame', callback => {
    const { callbacks } = harness();
    callbacks[callback]('ocr_progress', frame.message, frame);
    callbacks[callback]('ocr_progress', 'Local OCR finished', { ...frame, stage: 'done', current: 0, total: 0, done: true });
    expect(useChatStore.getState().ocrProgress).toBeNull();
  });

  it('reconnect events keep the banner live and clear it on done', () => {
    const { context } = harness();
    const onSystem = createReconnectSystemCallback({ ...context, convId: 'test', showResourceAlert: vi.fn() });
    onSystem('ocr_progress', frame.message, frame);
    expect(useChatStore.getState().ocrProgress?.conversationId).toBe('test');
    onSystem('ocr_progress', 'Local OCR finished', { ...frame, stage: 'done', done: true });
    expect(useChatStore.getState().ocrProgress).toBeNull();
  });

  it('a done frame from another conversation does not clear the active banner', () => {
    applyOcrProgress('test', frame.message, frame);
    applyOcrProgress('other', 'done', { ...frame, stage: 'done', done: true });
    expect(useChatStore.getState().ocrProgress?.conversationId).toBe('test');
  });

  it('stream completion and errors clear a leftover banner', () => {
    const { callbacks } = harness();
    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    callbacks.onDone('');
    expect(useChatStore.getState().ocrProgress).toBeNull();

    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    callbacks.onError('boom');
    expect(useChatStore.getState().ocrProgress).toBeNull();
  });

  it('switching conversations and resetting the chat clear the banner', () => {
    applyOcrProgress('test', frame.message, frame);
    useChatStore.getState().setConversationId('next');
    expect(useChatStore.getState().ocrProgress).toBeNull();

    applyOcrProgress('next', frame.message, frame);
    useChatStore.getState().resetChat();
    expect(useChatStore.getState().ocrProgress).toBeNull();
  });

  it('ignores OCR progress from an inactive stream session', () => {
    const { callbacks } = harness(false);
    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    expect(useChatStore.getState().ocrProgress).toBeNull();
  });
});
