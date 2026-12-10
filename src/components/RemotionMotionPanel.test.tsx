import { fireEvent, render, screen } from '@testing-library/react';
import { beforeEach, expect, it, vi } from 'vitest';
import { generateRemotionCode, remotionService } from '../services/remotionService';
import { useUIStore } from '../stores/useUIStore';
import RemotionMotionPanel from './RemotionMotionPanel';

vi.mock('../services/remotionService', async (importOriginal) => ({
  ...await importOriginal<typeof import('../services/remotionService')>(),
  generateRemotionCode: vi.fn(),
  remotionService: {
    scanProjects: vi.fn(), createProject: vi.fn(), listCompositions: vi.fn(), render: vi.fn(),
  },
}));

beforeEach(() => {
  vi.resetAllMocks();
  useUIStore.getState().setLanguage('en');
  vi.mocked(remotionService.scanProjects).mockResolvedValue([]);
});

it('offers a template from the empty project list and sends its ID, not its translated name', async () => {
  vi.mocked(remotionService.createProject).mockRejectedValue('Folder is read-only');
  render(<RemotionMotionPanel />);
  expect(screen.getByRole('heading', { name: 'Remotion video editor' })).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
  expect(await screen.findByText('Describe an animation or choose a template to create your first project.')).toBeInTheDocument();
  expect(screen.getByRole('heading', { name: 'Projects: 0' })).toBeInTheDocument();
  fireEvent.click(screen.getAllByRole('button', { name: 'Use a template' })[1]);
  fireEvent.change(screen.getByLabelText('Project name'), { target: { value: 'intro' } });
  fireEvent.change(screen.getByLabelText('Destination folder'), { target: { value: '/videos' } });
  fireEvent.click(screen.getByRole('button', { name: /Logo reveal/ }));
  fireEvent.click(screen.getByRole('button', { name: 'Create project' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Folder is read-only');
  expect(remotionService.createProject).toHaveBeenCalledWith('intro', '/videos', 'logo-reveal');
});

it('uses the displayed example as the prompt and shows a translated generation error', async () => {
  vi.mocked(generateRemotionCode).mockResolvedValue({ success: false });
  render(<RemotionMotionPanel />);
  const example = screen.getByRole('button', { name: /Create a three-second frosted glass transition/ });
  fireEvent.click(example);
  expect(screen.getByLabelText('Describe your animation')).toHaveValue(example.textContent);
  fireEvent.click(screen.getByRole('button', { name: 'Generate video' }));
  expect(await screen.findByRole('alert')).toHaveTextContent('Could not generate the video code. Check the prompt and try again.');
  expect(generateRemotionCode).toHaveBeenCalledWith(example.textContent, 'claude-sonnet-4-6', expect.any(Function));
});

it('shows composition measurements and the render result without translating identifiers or paths', async () => {
  const path = 'C:\\videos\\intro';
  const output = `${path}\\out\\Opening.webm`;
  vi.mocked(remotionService.scanProjects).mockResolvedValue([
    { name: 'Intro', path, compositions: [], has_node_modules: true, created_at: '' },
  ]);
  vi.mocked(remotionService.listCompositions).mockResolvedValue([
    { id: 'Opening', width: 1920, height: 1080, duration_in_frames: 60, fps: 30 },
  ]);
  vi.mocked(remotionService.render).mockResolvedValue({ success: true, output_file: output, duration_secs: 2.4 });
  render(<RemotionMotionPanel />);
  fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
  fireEvent.click(await screen.findByRole('button', { name: 'View compositions' }));
  expect(await screen.findByRole('heading', { name: 'Render settings' })).toBeInTheDocument();
  expect(screen.getByText('Frames: 60')).toBeInTheDocument();
  expect(screen.getByText('2.0 s')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'WebM (VP9)' }));
  expect(screen.getByLabelText('Output path')).toHaveAttribute('placeholder', `Default: ${output}`);
  fireEvent.click(screen.getByRole('button', { name: 'Render video' }));
  expect(await screen.findByText(`Output: ${output}`)).toBeInTheDocument();
  expect(screen.getByText('Render time: 2.4 s')).toBeInTheDocument();
  expect(remotionService.render).toHaveBeenCalledWith({ projectPath: path, compositionId: 'Opening', outputPath: output, fps: 30 });
});
