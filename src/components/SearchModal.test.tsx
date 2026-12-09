import { fireEvent, render, screen } from '@testing-library/react';
import { MemoryRouter, Route, Routes, useLocation } from 'react-router-dom';
import { beforeEach, expect, it, vi } from 'vitest';
import SearchModal from './SearchModal';
import { useUIStore } from '../stores/useUIStore';
import en from '../locales/en.json';

const now = new Date().toISOString();
const chats = [
  { id: 'a', title: 'Release notes', updated_at: now, created_at: now },
  { id: 'b', title: 'gRPC design', updated_at: now, created_at: now },
  { id: 'c', title: 'gRPC rollout', updated_at: now, created_at: now },
];
function Where() { return <div data-testid="where">{useLocation().pathname}</div>; }
const renderModal = (onClose = vi.fn()) => {
  render(<MemoryRouter><SearchModal isOpen onClose={onClose} chats={chats} /><Routes><Route path="*" element={<Where />} /></Routes></MemoryRouter>);
  return onClose;
};

beforeEach(() => { useUIStore.setState({ language: 'en' }); });

it('filters, moves with arrow keys and opens the highlighted chat with Enter', () => {
  const onClose = renderModal();
  const input = screen.getByRole('combobox');
  fireEvent.change(input, { target: { value: 'grpc' } });
  expect(screen.getAllByRole('option')).toHaveLength(2);
  expect(screen.getByRole('option', { name: /gRPC design/ })).toHaveAttribute('aria-selected', 'true');
  fireEvent.keyDown(input, { key: 'ArrowDown' });
  expect(screen.getByRole('option', { name: /gRPC rollout/ })).toHaveAttribute('aria-selected', 'true');
  fireEvent.keyDown(input, { key: 'Enter' });
  expect(screen.getByTestId('where')).toHaveTextContent('/chat/c');
  expect(onClose).toHaveBeenCalled();
});

it('closes with Escape even when focus is not in the input', () => {
  const onClose = renderModal();
  fireEvent.keyDown(screen.getByRole('button', { name: en.chatChrome.close }), { key: 'Escape' });
  expect(onClose).toHaveBeenCalled();
});

it('shows the empty state when nothing matches', () => {
  renderModal();
  fireEvent.change(screen.getByRole('combobox'), { target: { value: 'zzz' } });
  expect(screen.queryAllByRole('option')).toHaveLength(0);
  expect(screen.getByText(en.customize.noResultsSearch)).toBeInTheDocument();
});
