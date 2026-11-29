import { beforeEach, describe, expect, it, vi } from 'vitest';
import { applyOcrProgress, createReconnectSystemCallback, createStreamCallbacks } from './createStreamCallbacks';
import { useChatStore } from '../../stores/useChatStore';

vi.mock('../../api', () => ({ getConversation: vi.fn(), getContextSize: vi.fn(), getAttachmentUrl: vi.fn(), compactConversation: vi.fn() }));
vi.mock('../../api/conversations', () => ({ persistMessages: vi.fn() }));
vi.mock('../../pyodideRunner', () => ({ executeCode: vi.fn(), sendCodeResult: vi.fn() }));
vi.mock('../../hooks/useAnalytics', () => ({ trackTokensUsed: vi.fn() }));

function harness(active = true, conversationId = 'test') {
  const ctx: any = {
    conversationId, streamRequestId: 1, isStreamSessionActive: () => active,
    setMessagesFor: vi.fn(), setMessages: vi.fn(),
    removeStreaming: vi.fn(), clearStreamSession: vi.fn(), messagesBufferRef: { current: new Map() },
    activeRequestCountRef: { current: 1 }, viewingIdRef: { current: conversationId }, abortControllerRef: { current: null },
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

function stored(conversationId: string) {
  return useChatStore.getState().ocrProgressByConversation[conversationId] ?? null;
}

describe('OCR progress', () => {
  beforeEach(() => useChatStore.setState({ ocrProgressByConversation: {} }));

  it.each(['onSystemEvents', 'onSystemEventsLight'] as const)('%s stores the latest frame for its conversation', callback => {
    const { callbacks } = harness();
    callbacks[callback]('ocr_progress', frame.message, frame);
    expect(stored('test')).toEqual({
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
    expect(stored('test')).toBeNull();
  });

  it('reconnect events keep the banner live and clear it on done', () => {
    const { context } = harness();
    const onSystem = createReconnectSystemCallback({ ...context, convId: 'test', showResourceAlert: vi.fn() });
    onSystem('ocr_progress', frame.message, frame);
    expect(stored('test')?.conversationId).toBe('test');
    onSystem('ocr_progress', 'Local OCR finished', { ...frame, stage: 'done', done: true });
    expect(stored('test')).toBeNull();
  });

  it('concurrent conversations keep independent progress', () => {
    applyOcrProgress('a', 'page 3', { ...frame, page: 3, message: 'PDF page 3: detecting text' });
    applyOcrProgress('b', 'page 1', { ...frame, phase: 'pdf_page', page: 1, message: 'PDF page 1: recognizing text' });

    expect(stored('a')).toMatchObject({ conversationId: 'a', page: 3, message: 'PDF page 3: detecting text' });
    expect(stored('b')).toMatchObject({ conversationId: 'b', phase: 'pdf_page', page: 1, message: 'PDF page 1: recognizing text' });
  });

  it('a background frame never overwrites another conversation', () => {
    applyOcrProgress('a', 'page 3', { ...frame, message: 'PDF page 3: recognizing text' });
    applyOcrProgress('b', 'page 1', { ...frame, message: 'PDF page 1: detecting text' });
    // Conversation A keeps streaming while B is in the foreground.
    applyOcrProgress('a', 'page 4', { ...frame, message: 'PDF page 4: recognizing text' });
    expect(stored('a')?.message).toBe('PDF page 4: recognizing text');
    expect(stored('b')?.message).toBe('PDF page 1: detecting text');
  });

  it('a done frame clears only its own conversation', () => {
    applyOcrProgress('a', 'working', frame);
    applyOcrProgress('b', 'working', frame);
    applyOcrProgress('a', 'done', { ...frame, stage: 'done', done: true });
    expect(stored('a')).toBeNull();
    expect(stored('b')?.conversationId).toBe('b');
  });

  it('switching conversations keeps background progress and restores it on return', () => {
    applyOcrProgress('a', 'page 3', { ...frame, message: 'page 3' });
    useChatStore.getState().setConversationId('b');
    // Background conversation A is still identifiable after the switch.
    expect(stored('a')?.conversationId).toBe('a');
    useChatStore.getState().setConversationId('a');
    expect(stored('a')?.message).toBe('page 3');
    expect(stored('b')).toBeNull();
  });

  it('stream completion and errors clear only that stream conversation', () => {
    const { callbacks } = harness();
    applyOcrProgress('background', 'still running', { ...frame, message: 'still running' });
    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    callbacks.onDone('');
    expect(stored('test')).toBeNull();
    expect(stored('background')?.message).toBe('still running');

    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    callbacks.onError('boom');
    expect(stored('test')).toBeNull();
    expect(stored('background')?.message).toBe('still running');
  });

  it('resetting the chat clears every conversation', () => {
    applyOcrProgress('a', 'working', { ...frame, message: 'working' });
    applyOcrProgress('b', 'working', { ...frame, message: 'working' });
    useChatStore.getState().resetChat();
    expect(useChatStore.getState().ocrProgressByConversation).toEqual({});
  });

  it('ignores OCR progress from an inactive stream session', () => {
    const { callbacks } = harness(false);
    callbacks.onSystemEvents('ocr_progress', frame.message, frame);
    expect(stored('test')).toBeNull();
  });
});
