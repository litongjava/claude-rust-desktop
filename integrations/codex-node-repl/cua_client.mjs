/**
 * Zero-dependency stdio MCP client for invoking DeepSeek Code's native Rust
 * Computer Use engine (`dcl cua mcp`) from Codex's `node_repl` or any Node.js runtime.
 *
 * Example inside Codex `node_repl`:
 *   var { createDclCua } = await import('file:///.../integrations/codex-node-repl/cua_client.mjs');
 *   var cua = await createDclCua({ dclPath: 'dcl' });
 *   var apps = await cua.listApps();
 *   nodeRepl.write(JSON.stringify(apps));
 *   var state = await cua.getAppState({ app: 'Notepad', include_screenshot: true });
 *   if (state.imageBytes) {
 *     await nodeRepl.emitImage({ bytes: state.imageBytes, mimeType: state.mimeType });
 *   }
 *   await cua.close();
 */
import { spawn } from 'node:child_process';
import readline from 'node:readline';

export async function createDclCua(options = {}) {
  const command = options.dclPath || process.env.DCL_PATH || 'dcl';
  const args = Array.isArray(options.args) ? options.args : ['cua', 'mcp'];
  const child = spawn(command, args, {
    stdio: ['pipe', 'pipe', 'pipe'],
    windowsHide: true,
  });

  let nextId = 1;
  const pending = new Map();
  let stderrBuf = '';
  child.stderr.on('data', (chunk) => {
    stderrBuf += String(chunk);
  });

  const rl = readline.createInterface({ input: child.stdout });
  rl.on('line', (line) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg;
    try {
      msg = JSON.parse(trimmed);
    } catch {
      return;
    }
    if (msg && msg.id !== undefined && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) {
        reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      } else {
        resolve(msg.result);
      }
    }
  });

  child.on('exit', (code) => {
    for (const { reject } of pending.values()) {
      reject(new Error(`dcl cua mcp exited with code ${code}: ${stderrBuf.trim()}`));
    }
    pending.clear();
  });

  function request(method, params = {}) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      pending.set(id, { resolve, reject });
      const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n';
      child.stdin.write(payload, (err) => {
        if (err) {
          pending.delete(id);
          reject(err);
        }
      });
    });
  }

  await request('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: 'codex-node-repl-cua-client', version: '1.0.0' },
  });

  async function call(name, toolArgs = {}) {
    const res = await request('tools/call', { name, arguments: toolArgs });
    const content = Array.isArray(res?.content) ? res.content : [];
    const textBlock = content.find((c) => c.type === 'text');
    const imageBlock = content.find((c) => c.type === 'image');
    if (res?.isError) {
      throw new Error(textBlock?.text || `dcl cua tool '${name}' failed`);
    }
    let data = textBlock?.text ?? null;
    if (typeof data === 'string') {
      try {
        data = JSON.parse(data);
      } catch {
        // leave plain text
      }
    }
    const imageBytes = imageBlock?.data ? Buffer.from(imageBlock.data, 'base64') : null;
    return {
      data,
      imageBytes,
      mimeType: imageBlock?.mimeType || null,
    };
  }

  return Object.freeze({
    call,
    listTools: () => request('tools/list', {}),
    listApps: () => call('list_apps', {}),
    listWindows: (app) => call('list_windows', { app }),
    getAppState: (params) => call('get_app_state', params),
    click: (params) => call('click', params),
    performSecondaryAction: (params) => call('perform_secondary_action', params),
    scroll: (params) => call('scroll', params),
    drag: (params) => call('drag', params),
    typeText: (params) => call('type_text', params),
    pressKey: (params) => call('press_key', params),
    setValue: (params) => call('set_value', params),
    createDesktop: (name) => call('create_desktop', name ? { name } : {}),
    launchInDesktop: (command, args = []) => call('launch_in_desktop', { command, args }),
    closeDesktop: (terminateProcesses = true) => call('close_desktop', { terminate_processes: terminateProcesses }),
    async close() {
      rl.close();
      child.stdin.end();
      child.kill();
    },
  });
}
