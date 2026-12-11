import { afterEach, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { invokeDesktop } from '../platform/native';
import KnowledgePanel, { fitGraphToCanvas } from './KnowledgePanel';

vi.mock('../platform/native', () => ({ invokeDesktop: vi.fn() }));
vi.mock('../hooks/useI18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }));
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it.each([300, 800])('fits every node inside a %i pixel canvas', width => {
  const points = [{ x: -20, y: 10 }, { x: 250, y: 200 }, { x: 840, y: 690 }];
  const positions = fitGraphToCanvas(points, width, 400);
  expect(positions).toHaveLength(points.length);
  for (const { x, y } of positions) {
    expect(x).toBeGreaterThanOrEqual(14);
    expect(x).toBeLessThanOrEqual(width - 14);
    expect(y).toBeGreaterThanOrEqual(14);
    expect(y).toBeLessThanOrEqual(400 - 14);
  }
  expect(fitGraphToCanvas([points[1]], width, 400)).toEqual([{ x: width / 2, y: 200 }]);
});

it('draws on switching to graph with detail open and redraws on pane resize', async () => {
  const note = { id: 'one', title: 'Release', content: '', tags: [], links: [], backlinks: [] };
  vi.mocked(invokeDesktop).mockImplementation(async command => command === 'kb_list'
    ? [note] : { nodes: [note], edges: [] });
  let width = 300;
  vi.spyOn(Element.prototype, 'clientWidth', 'get').mockImplementation(() => width);
  vi.spyOn(Element.prototype, 'clientHeight', 'get').mockReturnValue(400);
  const ctx = { arc: vi.fn(), fillText: vi.fn(), scale: vi.fn(), clearRect: vi.fn(), beginPath: vi.fn(), fill: vi.fn(), stroke: vi.fn() };
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(ctx as unknown as CanvasRenderingContext2D);
  let resize: () => void;
  vi.stubGlobal('ResizeObserver', class {
    constructor(callback: () => void) { resize = callback; }
    observe() {} disconnect() {}
  });
  render(<KnowledgePanel />);
  fireEvent.click(screen.getByRole('button', { name: 'knowledge.listView' }));
  fireEvent.click(await screen.findByText('Release'));
  fireEvent.click(screen.getByRole('button', { name: 'knowledge.graphView' }));
  expect(ctx.arc).toHaveBeenLastCalledWith(150, 200, 12, 0, Math.PI * 2);
  width = 800;
  act(() => resize());
  expect(ctx.arc).toHaveBeenLastCalledWith(400, 200, 12, 0, Math.PI * 2);
});
