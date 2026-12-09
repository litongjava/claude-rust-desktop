import { beforeEach, expect, it, vi } from 'vitest';
import { invokeDesktop } from '../platform/native';
import { taskAPI } from './tauriAPI';

vi.mock('../platform/native', () => ({ invokeDesktop: vi.fn(async () => undefined) }));
beforeEach(() => vi.mocked(invokeDesktop).mockClear());

it('passes each scheduled-task parameter as the camelCase key Tauri expects', async () => {
  await taskAPI.createTask({ name: 'Daily', cron_expression: '0 9 * * *', task_type: 'prompt', task_config: 'Summarize' });
  expect(invokeDesktop).toHaveBeenLastCalledWith('create_scheduled_task', {
    name: 'Daily', description: null, cronExpression: '0 9 * * *', taskType: 'prompt', taskConfig: 'Summarize',
    conversationId: null, isEnabled: true,
  });
  await taskAPI.updateTask({ id: 't1', is_enabled: false });
  expect(invokeDesktop).toHaveBeenLastCalledWith('update_scheduled_task', expect.objectContaining({ taskId: 't1', isEnabled: false, name: null }));
  await taskAPI.deleteTask('t1');
  expect(invokeDesktop).toHaveBeenLastCalledWith('delete_scheduled_task', { taskId: 't1' });
  await taskAPI.executeNow('t1');
  expect(invokeDesktop).toHaveBeenLastCalledWith('execute_task_now', { taskId: 't1' });
  await taskAPI.getTaskRuns('t1');
  expect(invokeDesktop).toHaveBeenLastCalledWith('get_task_runs', { taskId: 't1', limit: null });
});
