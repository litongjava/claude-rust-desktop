import path from 'path';
import fs from 'fs';
import os from 'os';
import { defineConfig, loadEnv } from 'vite';
import react from '@vitejs/plugin-react';
import { isTrustedDevRequest, isWildcardHost } from './devServerGuard';

const devHost = process.env.TAURI_DEV_HOST;

const packageJson = JSON.parse(fs.readFileSync('./package.json', 'utf-8'));

// Mirrors deepseek_code_core::runtime::resolve_default_data_dir so the dev proxy reads
// the Bridge key from the directory the desktop backend actually uses.
function desktopDataDir(): string {
  return process.env.DEEPSEEK_CODE_DATA_DIR || path.join(os.homedir(), '.deepseek-code');
}

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, '.', '');
  return {
    base: './',
    plugins: [react(), {
      name: 'local-bridge-proxy-guard',
      configureServer(server) {
        server.middlewares.use((req, res, next) => {
          if (!req.url?.startsWith('/api/')) return next();
          const address = server.httpServer?.address();
          const boundAddress = typeof address === 'object' && address ? address.address : '';
          if (!isTrustedDevRequest(boundAddress, req.headers.host || '', req.headers.origin, req.headers['sec-fetch-site'])) {
            res.statusCode = 403;
            res.end('Local development requests only');
            return;
          }
          // Probe readiness without sending expected startup connection failures
          // through Vite's proxy error logger. Keep the same local-access guard.
          if (req.url.split('?')[0] === '/api/health' && req.method === 'GET') {
            res.setHeader('Content-Type', 'application/json');
            res.setHeader('Cache-Control', 'no-store');
            void (async () => {
              try {
                const response = await fetch('http://127.0.0.1:30085/health', { signal: AbortSignal.timeout(2000) });
                const health = await response.json();
                const ready = response.ok && health.status === 'healthy' && health.database === true;
                res.statusCode = ready ? 200 : 503;
                res.end(JSON.stringify({ status: ready ? 'healthy' : 'starting', database: ready }));
              } catch {
                res.statusCode = 503;
                res.end(JSON.stringify({ status: 'starting', database: false }));
              }
            })();
            return;
          }
          next();
        });
      },
    }],
    define: {
      __APP_VERSION__: JSON.stringify(packageJson.version),
    },
    resolve: {
      alias: {
        '@': path.resolve(__dirname, './src'),
      },
    },
    clearScreen: false,
    // Scan only the app's entry for dependencies; other HTML files under the
    // repository (src-tauri/writing-studio, legacy/) are not part of this build.
    optimizeDeps: { entries: ['index.html'] },
    server: {
      fs: { deny: ['**/dev-bridge-key', '**/.env', '**/.env.*', '**/*.{crt,pem}'] },
      port: 5200,
      strictPort: true,
      host: devHost || '127.0.0.1',
      proxy: {
        '/api': {
          target: 'http://127.0.0.1:30085',
          configure(proxy) {
            proxy.on('proxyReq', (proxyReq) => {
              const keyPath = path.join(desktopDataDir(), 'dev-bridge-key');
              try { proxyReq.setHeader('Authorization', `Bearer ${fs.readFileSync(keyPath, 'utf8').trim()}`); }
              catch { /* Bridge will return 401 until the desktop backend is ready. */ }
            });
          },
        },
      },
      // HMR follows the page host; pin it only when TAURI_DEV_HOST names a concrete address.
      hmr: { protocol: 'ws', ...(devHost && !isWildcardHost(devHost) ? { host: devHost } : {}), port: 5201 },
      // Cargo output, build artifacts and the legacy snapshot hold far more
      // files than the watcher limit allows and never feed the dev server.
      watch: { ignored: ['**/src-tauri/**', '**/target/**', '**/artifacts/**', '**/legacy/**'] },
    },
    envPrefix: ['VITE_', 'TAURI_ENV_*'],
    build: {
      outDir: 'dist',
      reportCompressedSize: false,
      target: process.env.TAURI_ENV_PLATFORM === 'windows' ? 'chrome105' : 'safari14',
      minify: mode === 'production' ? 'esbuild' : false,
      esbuild: {
        drop: mode === 'production' ? [] : [],
      },
      sourcemap: true,
      rollupOptions: {
        output: {
          manualChunks: {
            recharts: ['recharts'],
          },
        },
      },
    },
  };
});
