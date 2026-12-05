import { describe, expect, it } from 'vitest';
import { isTrustedDevRequest } from './devServerGuard';

const LAN = '192.168.31.151';

describe('dev server Bridge proxy guard', () => {
  it('keeps loopback requests working', () => {
    expect(isTrustedDevRequest('127.0.0.1', '127.0.0.1:5200', undefined, undefined)).toBe(true);
    expect(isTrustedDevRequest('127.0.0.1', 'localhost:5200', 'http://localhost:5200', 'same-origin')).toBe(true);
  });

  it('rejects other hosts while bound to loopback', () => {
    expect(isTrustedDevRequest('127.0.0.1', `${LAN}:5200`, undefined, undefined)).toBe(false);
    expect(isTrustedDevRequest('127.0.0.1', 'evil.com:5200', undefined, undefined)).toBe(false);
  });

  it('trusts IP literals when bound to all interfaces', () => {
    for (const bound of ['0.0.0.0', '::']) {
      expect(isTrustedDevRequest(bound, `${LAN}:5200`, `http://${LAN}:5200`, 'same-origin')).toBe(true);
      expect(isTrustedDevRequest(bound, '[fe80::1]:5200', undefined, undefined)).toBe(true);
      expect(isTrustedDevRequest(bound, '127.0.0.1:5200', undefined, undefined)).toBe(true);
    }
  });

  it('refuses DNS names and rebinding-style origins when bound to all interfaces', () => {
    expect(isTrustedDevRequest('0.0.0.0', 'evil.com:5200', 'http://evil.com:5200', 'same-origin')).toBe(false);
    expect(isTrustedDevRequest('0.0.0.0', `${LAN}:5200`, 'http://evil.com', 'cross-site')).toBe(false);
    expect(isTrustedDevRequest('0.0.0.0', `${LAN}:5200`, 'null', 'same-origin')).toBe(false);
  });

  it('trusts only the bound address when it is a concrete non-loopback IP', () => {
    expect(isTrustedDevRequest(LAN, `${LAN}:5200`, undefined, undefined)).toBe(true);
    expect(isTrustedDevRequest(LAN, '192.168.31.9:5200', undefined, undefined)).toBe(false);
    expect(isTrustedDevRequest(LAN, 'localhost:5200', undefined, undefined)).toBe(true);
  });
});
