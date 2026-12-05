const LOOPBACK_HOSTS = ['127.0.0.1:5200', 'localhost:5200'];

export function isWildcardHost(host: string): boolean {
  return host === '0.0.0.0' || host === '::';
}

function hostNameOf(host: string): string {
  const match = /^(?:\[([^\]]+)\]|([^:]+))(?::\d+)?$/.exec(host);
  return (match?.[1] ?? match?.[2] ?? '').toLowerCase();
}

function isIpLiteral(host: string): boolean {
  return /^\d{1,3}(?:\.\d{1,3}){3}$/.test(host) || host.includes(':');
}

function originHostOf(origin: string): string | null {
  try {
    return new URL(origin).host.toLowerCase();
  } catch {
    return null;
  }
}

/**
 * Decide whether a dev-server request may reach the local Bridge proxy.
 * The proxy injects the local Bridge key, so a dev server exposed through
 * TAURI_DEV_HOST or `--host` must not accept arbitrary Host names: requests
 * addressed to an IP literal (or loopback) stay usable, while DNS names are
 * refused so DNS rebinding cannot borrow a browser's same-origin request.
 */
export function isTrustedDevRequest(
  boundAddress: string,
  hostHeader: string,
  origin: string | undefined,
  fetchSite: string | undefined,
): boolean {
  if (fetchSite === 'cross-site') return false;
  const host = hostHeader.toLowerCase();
  const bound = boundAddress.toLowerCase();
  const name = hostNameOf(host);
  const trustedHost = LOOPBACK_HOSTS.includes(host)
    || (isWildcardHost(bound)
      ? name === 'localhost' || isIpLiteral(name)
      : name !== '' && name === bound);
  if (!trustedHost) return false;
  if (!origin) return true;
  const originHost = originHostOf(origin);
  return originHost !== null && (originHost === host || LOOPBACK_HOSTS.includes(originHost));
}
