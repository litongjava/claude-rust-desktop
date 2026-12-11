import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { invokeDesktop } from '../platform/native';
import LegacySessionImport from './LegacySessionImport';

vi.mock('../platform/native', () => ({ invokeDesktop: vi.fn() }));
vi.mock('../api/projects', () => ({listProjects: async () => ['one', 'two'].map(id => ({
  id, name: id, workspace_path: id, folders: [{trusted: true}],
}))}));

it('requires a successful session preview for the current project and source', async () => {
  render(<LegacySessionImport />);
  await screen.findByRole('option', {name:'two'});
  const project = screen.getByRole('combobox');
  const source = screen.getByRole('textbox');
  const preview = screen.getByRole('button', {name:'Preview session import'});
  const confirm = screen.getByRole('button', {name:'Back up and import sessions'});
  fireEvent.change(project, {target:{value:'one'}});
  fireEvent.change(source, {target:{value:'source-a'}});
  vi.mocked(invokeDesktop).mockRejectedValueOnce(new Error('empty source')).mockResolvedValue({preview:true});
  fireEvent.click(preview);
  expect(await screen.findByRole('alert')).toHaveTextContent('empty source');
  expect(confirm).toBeDisabled();
  for (const [input, value] of [[source, 'source-b'], [project, 'two']] as const) {
    fireEvent.click(preview);
    await waitFor(() => expect(confirm).toBeEnabled());
    fireEvent.change(input, {target:{value}});
    expect(confirm).toBeDisabled();
    expect(screen.queryByRole('status')).not.toBeInTheDocument();
  }
  fireEvent.click(preview);
  await waitFor(() => expect(confirm).toBeEnabled());
  fireEvent.click(confirm);
  expect(invokeDesktop).toHaveBeenLastCalledWith('peripheral_command', {request:{
    action:'session_import', source:'source-b', project_id:'two', preview:false,
  }});
  await waitFor(() => expect(preview).toBeEnabled());
  expect(confirm).toBeDisabled();
});
