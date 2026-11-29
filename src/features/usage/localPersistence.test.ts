import { expect, it, vi } from 'vitest';
import { aggregateUsage } from './model';
import { saveLocalConversations, getLocalMessages } from '../../services/localStorageService';
vi.mock('../../services/bridgeConnection', async (original) => ({
  ...await original<object>(), hasBridge: false, useDevProxy: false,
}));
import { persistMessages, getConversation } from '../../api';

it('keeps current measured usage after saving and opening a local conversation', async () => {
  const id = 'local-usage';
  saveLocalConversations([{ id, created_at:'', updated_at:'', message_count:0 }]);
  const normalizedUsage = { input_uncached:20, cache_read:75, cache_write:5, output:3 };
  const requests = ['a','b'].map(id => ({ id, normalizedUsage, inputTokens:100, totalTokens:103 }));
  const session = { requests:2, measured_requests:2, input_uncached:40, cache_read:150, cache_write:10,
    output:6, input_including_cache:200, total:206 };
  const messages = [{ id:'reply', role:'assistant', content:'ok', requestSnapshots:requests, usageTotals:{ session, message:session } }];
  expect(aggregateUsage(messages).total).toBe(206);
  persistMessages(id, messages);
  const saved = getLocalMessages(id);
  expect(saved[0].requestSnapshots).toHaveLength(2);
  const reopened = await getConversation(id);
  const { total, available } = aggregateUsage(reopened.messages);
  expect(saved[0]).toHaveProperty('usageTotals', { session, message: session });
  expect(reopened.messages[0].usageTotals).toEqual({ session, message: session });
  expect({ total, available }).toEqual({ total:206, available:true });
});
