import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { useUIStore } from '../../stores/useUIStore';
import DesignPanel from './DesignPanel';

beforeEach(() => useUIStore.getState().setLanguage('en'));

function renderPanel() {
  const canvas = { sendMessage: vi.fn(), getPreviewContent: () => '<main/>', reloadPreview: vi.fn() };
  const onSave = vi.fn();
  render(<DesignPanel canvasRef={{ current: canvas }} savedDesigns={[]} onSave={onSave}
    onApply={vi.fn()} onLoadDesign={vi.fn()} onDeleteDesign={vi.fn()} />);
  return { canvas, onSave };
}

it('invites the user to save the first design and passes its name and content to the save handler', () => {
  const { onSave } = renderPanel();
  expect(screen.getByRole('heading', { name: 'Design panel' })).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Saved designs' }));
  expect(screen.getByRole('heading', { name: 'Saved designs: 0' })).toBeInTheDocument();
  expect(screen.getByText('Save a design to see it here.')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Save current design' }));
  fireEvent.change(screen.getByRole('textbox', { name: 'Design name' }), { target: { value: 'Draft' } });
  fireEvent.click(screen.getByRole('button', { name: 'Save design' }));
  expect(onSave).toHaveBeenCalledWith('Draft', '<main/>');
});

it('keeps canvas identifiers independent of component, preset, and layout labels', () => {
  const { canvas } = renderPanel();
  fireEvent.click(screen.getByRole('button', { name: 'Heading' }));
  expect(canvas.sendMessage).toHaveBeenLastCalledWith({ type: 'insert_component', payload: { name: 'heading' } });
  fireEvent.click(screen.getByRole('button', { name: 'Styles' }));
  fireEvent.click(screen.getByRole('button', { name: 'Elegant dark' }));
  expect(canvas.sendMessage).toHaveBeenLastCalledWith({ type: 'update_style', payload: expect.objectContaining({ id: 'elegant' }) });
  expect(screen.getByText('Padding: 24 px')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Layout' }));
  fireEvent.click(screen.getByRole('button', { name: /Two-column grid/ }));
  expect(canvas.sendMessage).toHaveBeenLastCalledWith({ type: 'apply_layout', payload: { name: 'grid_2' } });
});
