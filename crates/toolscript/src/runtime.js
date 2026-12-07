// ToolScript capability prelude.
//
// This script is evaluated in a fresh global realm before the user body. It
// exposes `tools`, `log`, `console`, `args`, plus lightweight Node/Web standard
// APIs (`TextEncoder`, `TextDecoder`, `atob`, `btoa`, `Buffer`, `URL`,
// `URLSearchParams`, `setTimeout`, `clearTimeout`, `path`, `crypto`, read-only
// workspace-sandboxed `fs`, and `require`), and deletes all raw host bridges
// before user code runs.
(() => {
  const parse = JSON.parse;
  const config = parse(__toolscript_config);
  const args = parse(__toolscript_args);
  const rawCall = __toolscript_host_call;
  const rawLog = __toolscript_log;
  const rawCryptoUuid = __toolscript_crypto_uuid;
  const rawCryptoRandomBytes = __toolscript_crypto_random_bytes;
  const rawCryptoHash = __toolscript_crypto_hash;
  const rawBase64Encode = __toolscript_base64_encode;
  const rawBase64Decode = __toolscript_base64_decode;
  const rawSleep = __toolscript_sleep;
  const rawFsOp = __toolscript_fs_op;

  delete globalThis.__toolscript_host_call;
  delete globalThis.__toolscript_log;
  delete globalThis.__toolscript_config;
  delete globalThis.__toolscript_args;
  delete globalThis.__toolscript_crypto_uuid;
  delete globalThis.__toolscript_crypto_random_bytes;
  delete globalThis.__toolscript_crypto_hash;
  delete globalThis.__toolscript_base64_encode;
  delete globalThis.__toolscript_base64_decode;
  delete globalThis.__toolscript_sleep;
  delete globalThis.__toolscript_fs_op;

  const ErrorCtor = Error;
  const StringCtor = String;
  const Uint8ArrayCtor = Uint8Array;
  const MAX_CALL_NAME_BYTES = config.maxCallNameBytes;
  const MAX_LOG_BYTES = config.maxLogBytes;

  class ToolScriptError extends ErrorCtor {
    constructor(code, message) {
      super(StringCtor(message));
      this.name = 'ToolScriptError';
      this.code = StringCtor(code);
    }
  }

  // UTF-8 encoding & decoding helpers.
  function utf8Encode(text) {
    const str = StringCtor(text);
    const out = [];
    for (let i = 0; i < str.length; i++) {
      let code = str.charCodeAt(i);
      if (code < 0x80) {
        out.push(code);
      } else if (code < 0x800) {
        out.push(0xc0 | (code >> 6), 0x80 | (code & 0x3f));
      } else if (code >= 0xd800 && code <= 0xdbff) {
        const next = i + 1 < str.length ? str.charCodeAt(i + 1) : 0;
        if (next >= 0xdc00 && next <= 0xdfff) {
          code = 0x10000 + ((code - 0xd800) << 10) + (next - 0xdc00);
          i++;
          out.push(
            0xf0 | (code >> 18),
            0x80 | ((code >> 12) & 0x3f),
            0x80 | ((code >> 6) & 0x3f),
            0x80 | (code & 0x3f)
          );
        } else {
          out.push(0xef, 0xbf, 0xbd);
        }
      } else if (code >= 0xdc00 && code <= 0xdfff) {
        out.push(0xef, 0xbf, 0xbd);
      } else {
        out.push(0xe0 | (code >> 12), 0x80 | ((code >> 6) & 0x3f), 0x80 | (code & 0x3f));
      }
    }
    return new Uint8ArrayCtor(out);
  }

  function utf8Decode(bytes) {
    const u8 = bytes instanceof Uint8ArrayCtor ? bytes : new Uint8ArrayCtor(bytes);
    let out = '';
    for (let i = 0; i < u8.length; ) {
      const b0 = u8[i++];
      if (b0 < 0x80) {
        out += StringCtor.fromCharCode(b0);
      } else if ((b0 & 0xe0) === 0xc0 && i < u8.length) {
        const b1 = u8[i++];
        out += StringCtor.fromCharCode(((b0 & 0x1f) << 6) | (b1 & 0x3f));
      } else if ((b0 & 0xf0) === 0xe0 && i + 1 < u8.length) {
        const b1 = u8[i++];
        const b2 = u8[i++];
        out += StringCtor.fromCharCode(((b0 & 0x0f) << 12) | ((b1 & 0x3f) << 6) | (b2 & 0x3f));
      } else if ((b0 & 0xf8) === 0xf0 && i + 2 < u8.length) {
        const b1 = u8[i++];
        const b2 = u8[i++];
        const b3 = u8[i++];
        const cp = ((b0 & 0x07) << 18) | ((b1 & 0x3f) << 12) | ((b2 & 0x3f) << 6) | (b3 & 0x3f);
        const rel = cp - 0x10000;
        out += StringCtor.fromCharCode(0xd800 + (rel >> 10), 0xdc00 + (rel & 0x3ff));
      } else {
        out += '\ufffd';
      }
    }
    return out;
  }

  function utf8Length(text) {
    let bytes = 0;
    for (let index = 0; index < text.length; index++) {
      const code = text.charCodeAt(index);
      if (code < 0x80) {
        bytes += 1;
      } else if (code < 0x800) {
        bytes += 2;
      } else if (code >= 0xd800 && code <= 0xdbff) {
        const next = index + 1 < text.length ? text.charCodeAt(index + 1) : 0;
        if (next >= 0xdc00 && next <= 0xdfff) {
          bytes += 4;
          index++;
        } else {
          bytes += 3;
        }
      } else {
        bytes += 3;
      }
    }
    return bytes;
  }

  function bytesToHex(u8) {
    let out = '';
    for (let i = 0; i < u8.length; i++) {
      out += u8[i].toString(16).padStart(2, '0');
    }
    return out;
  }

  function hexToBytes(hexStr) {
    const clean = StringCtor(hexStr).trim();
    if (clean.length % 2 !== 0) {
      throw new ErrorCtor('Invalid hex string');
    }
    const out = new Uint8ArrayCtor(clean.length / 2);
    for (let i = 0; i < out.length; i++) {
      const byte = parseInt(clean.slice(i * 2, i * 2 + 2), 16);
      if (Number.isNaN(byte)) throw new ErrorCtor('Invalid hex character');
      out[i] = byte;
    }
    return out;
  }

  function decodeBase64ToBytes(text) {
    const res = parse(rawBase64Decode(StringCtor(text)));
    if (!res.ok) throw new ErrorCtor(res.error || 'Invalid base64');
    return new Uint8ArrayCtor(res.value);
  }

  function encodeBytesToBase64(u8) {
    return rawBase64Encode(Array.from(u8));
  }

  // Captured console/log (bounded, never writes to host stdout).
  let logBytes = 0;
  let logEntries = 0;
  function log(...parts) {
    let text = '';
    for (let index = 0; index < parts.length; index++) {
      if (index > 0) text += ' ';
      const item = parts[index];
      if (item !== null && typeof item === 'object') {
        try {
          text += JSON.stringify(item);
        } catch (_) {
          text += StringCtor(item);
        }
      } else {
        text += StringCtor(item);
      }
    }
    const bytes = utf8Length(text);
    const separator = logEntries === 0 ? 0 : 1;
    if (logBytes + separator + bytes > MAX_LOG_BYTES) {
      throw new ToolScriptError('log_limit', `log output exceeded the ${MAX_LOG_BYTES}-byte limit`);
    }
    logBytes += separator + bytes;
    logEntries += 1;
    rawLog(text);
  }

  async function callTool(name, value) {
    if (typeof name !== 'string' || name.length === 0) {
      throw new ToolScriptError('invalid_tool_name', 'tools.call requires a non-empty string tool name');
    }
    const nameBytes = utf8Length(name);
    if (nameBytes > MAX_CALL_NAME_BYTES) {
      throw new ToolScriptError(
        'invalid_tool_name',
        `tool name is ${nameBytes} bytes, above the ${MAX_CALL_NAME_BYTES}-byte limit`
      );
    }

    const replyText = await rawCall(name, value);
    let reply;
    try {
      reply = parse(replyText);
    } catch (_) {
      throw new ToolScriptError('host_protocol_error', 'tool host returned invalid JSON');
    }
    if (reply === null || typeof reply !== 'object') {
      throw new ToolScriptError('host_protocol_error', 'tool host returned a non-object reply');
    }
    if (reply.ok === true) {
      return reply.value;
    }

    const info = reply.error && typeof reply.error === 'object' ? reply.error : {};
    const error = new ToolScriptError(
      typeof info.code === 'string' ? info.code : 'tool_error',
      typeof info.message === 'string' ? info.message : 'tool call failed'
    );
    error.tool = typeof info.tool === 'string' ? info.tool : name;
    error.callId = typeof info.callId === 'number' ? info.callId : null;
    if (info.details !== undefined) error.details = info.details;
    throw error;
  }

  // TextEncoder / TextDecoder
  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(input = '') { return utf8Encode(input); }
  }
  class TextDecoder {
    constructor(label = 'utf-8') {
      this.encoding = StringCtor(label).toLowerCase();
    }
    decode(input = new Uint8ArrayCtor(0)) {
      if (input instanceof ArrayBuffer) return utf8Decode(new Uint8ArrayCtor(input));
      if (ArrayBuffer.isView(input)) return utf8Decode(new Uint8ArrayCtor(input.buffer, input.byteOffset, input.byteLength));
      return utf8Decode(input);
    }
  }

  // atob / btoa
  function btoa(input) {
    const str = StringCtor(input);
    const bytes = new Uint8ArrayCtor(str.length);
    for (let i = 0; i < str.length; i++) {
      const code = str.charCodeAt(i);
      if (code > 0xff) throw new ErrorCtor('btoa: character out of Latin1 range');
      bytes[i] = code;
    }
    return encodeBytesToBase64(bytes);
  }
  function atob(input) {
    const bytes = decodeBase64ToBytes(input);
    let out = '';
    for (let i = 0; i < bytes.length; i++) out += StringCtor.fromCharCode(bytes[i]);
    return out;
  }

  // Lightweight Buffer (extends Uint8Array)
  class Buffer extends Uint8ArrayCtor {
    static from(input, encoding = 'utf8') {
      if (typeof input === 'string') {
        const enc = StringCtor(encoding).toLowerCase();
        if (enc === 'utf8' || enc === 'utf-8') return new Buffer(utf8Encode(input));
        if (enc === 'base64') return new Buffer(decodeBase64ToBytes(input));
        if (enc === 'hex') return new Buffer(hexToBytes(input));
        if (enc === 'latin1' || enc === 'binary') {
          const out = new Buffer(input.length);
          for (let i = 0; i < input.length; i++) out[i] = input.charCodeAt(i) & 0xff;
          return out;
        }
        throw new ErrorCtor(`Unsupported Buffer encoding: ${encoding}`);
      }
      if (input instanceof ArrayBuffer) return new Buffer(new Uint8ArrayCtor(input));
      if (ArrayBuffer.isView(input)) {
        return new Buffer(new Uint8ArrayCtor(input.buffer, input.byteOffset, input.byteLength));
      }
      if (Array.isArray(input)) return new Buffer(input);
      throw new TypeError('Buffer.from expects a string, ArrayBuffer, TypedArray, or byte array');
    }

    static alloc(size, fill = 0) {
      const buf = new Buffer(size);
      if (fill !== 0) buf.fill(fill);
      return buf;
    }

    static isBuffer(obj) {
      return obj instanceof Buffer;
    }

    static byteLength(input, encoding = 'utf8') {
      if (typeof input === 'string') return Buffer.from(input, encoding).length;
      if (ArrayBuffer.isView(input)) return input.byteLength;
      if (input instanceof ArrayBuffer) return input.byteLength;
      return 0;
    }

    static concat(list, totalLength) {
      const items = list.map((x) => (x instanceof Uint8ArrayCtor ? x : Buffer.from(x)));
      const len = totalLength !== undefined ? totalLength : items.reduce((a, b) => a + b.length, 0);
      const out = new Buffer(len);
      let offset = 0;
      for (const item of items) {
        const copyLen = Math.min(item.length, len - offset);
        if (copyLen <= 0) break;
        out.set(item.subarray(0, copyLen), offset);
        offset += copyLen;
      }
      return out;
    }

    toString(encoding = 'utf8') {
      const enc = StringCtor(encoding).toLowerCase();
      if (enc === 'utf8' || enc === 'utf-8') return utf8Decode(this);
      if (enc === 'base64') return encodeBytesToBase64(this);
      if (enc === 'hex') return bytesToHex(this);
      if (enc === 'latin1' || enc === 'binary') {
        let out = '';
        for (let i = 0; i < this.length; i++) out += StringCtor.fromCharCode(this[i]);
        return out;
      }
      throw new ErrorCtor(`Unsupported Buffer encoding: ${encoding}`);
    }
  }

  // URLSearchParams & URL
  class URLSearchParams {
    constructor(init = '') {
      this._entries = [];
      if (typeof init === 'string') {
        const raw = init.startsWith('?') ? init.slice(1) : init;
        if (raw.length > 0) {
          for (const part of raw.split('&')) {
            const idx = part.indexOf('=');
            const k = decodeURIComponent((idx >= 0 ? part.slice(0, idx) : part).replace(/\+/g, ' '));
            const v = idx >= 0 ? decodeURIComponent(part.slice(idx + 1).replace(/\+/g, ' ')) : '';
            this._entries.push([k, v]);
          }
        }
      } else if (Array.isArray(init)) {
        for (const [k, v] of init) this._entries.push([StringCtor(k), StringCtor(v)]);
      } else if (init && typeof init === 'object') {
        for (const k of Object.keys(init)) this._entries.push([k, StringCtor(init[k])]);
      }
    }
    append(name, value) { this._entries.push([StringCtor(name), StringCtor(value)]); }
    get(name) {
      const key = StringCtor(name);
      for (const [k, v] of this._entries) if (k === key) return v;
      return null;
    }
    getAll(name) {
      const key = StringCtor(name);
      return this._entries.filter(([k]) => k === key).map(([, v]) => v);
    }
    has(name) { return this.get(name) !== null; }
    set(name, value) {
      const key = StringCtor(name);
      this._entries = this._entries.filter(([k]) => k !== key);
      this._entries.push([key, StringCtor(value)]);
    }
    delete(name) {
      const key = StringCtor(name);
      this._entries = this._entries.filter(([k]) => k !== key);
    }
    entries() { return this._entries[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      return this._entries
        .map(([k, v]) => `${encodeURIComponent(k)}=${encodeURIComponent(v)}`)
        .join('&');
    }
  }

  class URL {
    constructor(input, base) {
      let raw = StringCtor(input);
      if (base !== undefined) {
        const b = base instanceof URL ? base : new URL(base);
        if (!/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(raw)) {
          if (raw.startsWith('/')) {
            raw = `${b.origin}${raw}`;
          } else {
            const dir = b.pathname.replace(/[^/]*$/, '');
            raw = `${b.origin}${dir}${raw}`;
          }
        }
      }
      const m = raw.match(/^([a-zA-Z][a-zA-Z0-9+.-]*:)\/\/([^/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/);
      if (!m) throw new TypeError(`Invalid URL: ${raw}`);
      this.protocol = m[1].toLowerCase();
      this.host = m[2];
      const colonIdx = this.host.lastIndexOf(':');
      if (colonIdx >= 0 && !this.host.endsWith(']')) {
        this.hostname = this.host.slice(0, colonIdx);
        this.port = this.host.slice(colonIdx + 1);
      } else {
        this.hostname = this.host;
        this.port = '';
      }
      this.pathname = m[3] || '/';
      this.search = m[4] || '';
      this.hash = m[5] || '';
      this.searchParams = new URLSearchParams(this.search);
    }
    get origin() { return `${this.protocol}//${this.host}`; }
    get href() {
      const q = this.searchParams.toString();
      const searchStr = q ? `?${q}` : '';
      return `${this.protocol}//${this.host}${this.pathname}${searchStr}${this.hash}`;
    }
    toString() { return this.href; }
  }

  // setTimeout / clearTimeout (bounded by script timeout & cancellation)
  let nextTimerId = 1;
  const activeTimers = new Set();
  function setTimeout(fn, delayMs = 0, ...cbArgs) {
    if (typeof fn !== 'function') throw new TypeError('setTimeout requires a callback function');
    const id = nextTimerId++;
    activeTimers.add(id);
    const ms = Math.max(0, Math.floor(Number(delayMs) || 0));
    Promise.resolve(rawSleep(ms)).then(() => {
      if (!activeTimers.has(id)) return;
      activeTimers.delete(id);
      fn(...cbArgs);
    });
    return id;
  }
  function clearTimeout(id) {
    activeTimers.delete(id);
  }

  // POSIX-style path module
  function normalizePath(p) {
    const str = StringCtor(p).replace(/\\/g, '/');
    if (str.length === 0) return '.';
    const isAbs = str.startsWith('/');
    const parts = str.split('/');
    const stack = [];
    for (const part of parts) {
      if (!part || part === '.') continue;
      if (part === '..') {
        if (stack.length > 0 && stack[stack.length - 1] !== '..') stack.pop();
        else if (!isAbs) stack.push('..');
      } else {
        stack.push(part);
      }
    }
    const joined = stack.join('/');
    if (isAbs) return '/' + joined;
    return joined || '.';
  }
  const pathMod = Object.freeze({
    sep: '/',
    normalize: normalizePath,
    isAbsolute(p) { return StringCtor(p).startsWith('/'); },
    join(...segments) {
      return normalizePath(segments.filter((s) => s !== undefined && s !== null && StringCtor(s).length > 0).join('/'));
    },
    resolve(...segments) {
      let resolved = '';
      for (let i = segments.length - 1; i >= 0; i--) {
        const seg = StringCtor(segments[i]);
        if (!seg) continue;
        resolved = resolved ? `${seg}/${resolved}` : seg;
        if (seg.startsWith('/')) break;
      }
      return normalizePath(resolved.startsWith('/') ? resolved : `/${resolved}`);
    },
    dirname(p) {
      const n = normalizePath(p);
      if (n === '/') return '/';
      const idx = n.lastIndexOf('/');
      if (idx < 0) return '.';
      if (idx === 0) return '/';
      return n.slice(0, idx);
    },
    basename(p, ext) {
      const n = normalizePath(p);
      const idx = n.lastIndexOf('/');
      let base = idx >= 0 ? n.slice(idx + 1) : n;
      if (ext && base.endsWith(ext)) base = base.slice(0, -ext.length);
      return base;
    },
    extname(p) {
      const base = pathMod.basename(p);
      const idx = base.lastIndexOf('.');
      return idx > 0 ? base.slice(idx) : '';
    },
  });

  // Rust-backed crypto module
  const cryptoMod = Object.freeze({
    randomUUID() { return rawCryptoUuid(); },
    randomBytes(size) {
      const res = parse(rawCryptoRandomBytes(Math.max(0, Math.floor(Number(size) || 0))));
      if (!res.ok) throw new ErrorCtor(res.error || 'randomBytes failed');
      return Buffer.from(res.value, 'base64');
    },
    createHash(algorithm) {
      const chunks = [];
      const hashObj = {
        update(data, encoding = 'utf8') {
          chunks.push(typeof data === 'string' ? Buffer.from(data, encoding) : Buffer.from(data));
          return hashObj;
        },
        digest(encoding = 'hex') {
          const all = Buffer.concat(chunks);
          const res = parse(rawCryptoHash(StringCtor(algorithm), all.toString('base64')));
          if (!res.ok) throw new ErrorCtor(res.error || 'hash failed');
          const hex = res.value;
          const enc = StringCtor(encoding).toLowerCase();
          if (enc === 'hex') return hex;
          if (enc === 'base64') return Buffer.from(hex, 'hex').toString('base64');
          return Buffer.from(hex, 'hex');
        },
      };
      return hashObj;
    },
  });

  // Read-only workspace-sandboxed fs module (writes intentionally require tools.call)
  function runFs(op, targetPath) {
    const res = parse(rawFsOp(op, StringCtor(targetPath)));
    if (!res.ok) throw new ErrorCtor(res.error || `fs.${op} failed`);
    return res.value;
  }
  function rejectFsWrite(method) {
    throw new ToolScriptError(
      'fs_read_only',
      `fs.${method} is disabled in ToolScript to preserve workspace permissions; use await tools.call("Write" | "Edit", ...) instead`
    );
  }
  const fsMod = Object.freeze({
    existsSync(p) { return Boolean(runFs('exists', p)); },
    readFileSync(p, options) {
      const b64 = runFs('readFile', p);
      const buf = Buffer.from(b64, 'base64');
      const enc = typeof options === 'string' ? options : options && options.encoding;
      return enc ? buf.toString(enc) : buf;
    },
    readdirSync(p) { return runFs('readdir', p); },
    statSync(p) {
      const s = runFs('stat', p);
      return Object.freeze({
        size: s.size,
        mtimeMs: s.mtimeMs,
        isFile: () => Boolean(s.isFile),
        isDirectory: () => Boolean(s.isDirectory),
      });
    },
    writeFileSync() { rejectFsWrite('writeFileSync'); },
    appendFileSync() { rejectFsWrite('appendFileSync'); },
    unlinkSync() { rejectFsWrite('unlinkSync'); },
    rmSync() { rejectFsWrite('rmSync'); },
    mkdirSync() { rejectFsWrite('mkdirSync'); },
  });
  const fsPromisesMod = Object.freeze({
    readFile: async (p, options) => fsMod.readFileSync(p, options),
    readdir: async (p) => fsMod.readdirSync(p),
    stat: async (p) => fsMod.statSync(p),
    writeFile: async () => rejectFsWrite('promises.writeFile'),
  });

  const builtinModules = {
    path: pathMod,
    'node:path': pathMod,
    crypto: cryptoMod,
    'node:crypto': cryptoMod,
    buffer: Object.freeze({ Buffer }),
    'node:buffer': Object.freeze({ Buffer }),
    url: Object.freeze({ URL, URLSearchParams }),
    'node:url': Object.freeze({ URL, URLSearchParams }),
    fs: Object.freeze({ ...fsMod, promises: fsPromisesMod }),
    'node:fs': Object.freeze({ ...fsMod, promises: fsPromisesMod }),
    'fs/promises': fsPromisesMod,
    'node:fs/promises': fsPromisesMod,
  };

  function require(moduleName) {
    const name = StringCtor(moduleName);
    if (Object.prototype.hasOwnProperty.call(builtinModules, name)) {
      return builtinModules[name];
    }
    throw new ToolScriptError(
      'module_not_found',
      `Cannot find module '${name}'. Built-in modules: path, crypto, buffer, url, fs, fs/promises (npm / external node_modules are not supported).`
    );
  }

  const tools = Object.freeze({ call: callTool });
  const console = Object.freeze({ log, info: log, warn: log, error: log, debug: log });

  function expose(name, value) {
    Object.defineProperty(globalThis, name, {
      value,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  }
  expose('tools', tools);
  expose('log', log);
  expose('console', console);
  expose('args', args);
  expose('TextEncoder', TextEncoder);
  expose('TextDecoder', TextDecoder);
  expose('atob', atob);
  expose('btoa', btoa);
  expose('Buffer', Buffer);
  expose('URL', URL);
  expose('URLSearchParams', URLSearchParams);
  expose('setTimeout', setTimeout);
  expose('clearTimeout', clearTimeout);
  expose('path', pathMod);
  expose('crypto', cryptoMod);
  expose('fs', builtinModules.fs);
  expose('require', require);
})();
