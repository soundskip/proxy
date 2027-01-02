const token = location.hash.slice(1);
if (location.hash) history.replaceState(null, '', '/');
export const authorized = /^[0-9a-f]{64}$/.test(token);

async function request(name, payload, signal) {
  let response;
  try {
    response = await fetch('/api/' + name, {
      method: 'POST',
      mode: 'same-origin',
      credentials: 'omit',
      redirect: 'error',
      cache: 'no-store',
      headers: { Authorization: 'Bearer ' + token, 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
      signal,
    });
  } catch (error) {
    if (error.name === 'AbortError') throw error;
    throw new Error('Could not reach the local proxy. Check that it is still running.');
  }
  if (response.status === 403 || response.status === 401) {
    throw new Error('Open the latest private link from your terminal.');
  }
  if (!response.ok) {
    const message = await response.json().catch(() => ({}));
    throw new Error(message.error || 'The request failed.');
  }
  return response;
}

export async function api(name, payload = {}, signal) {
  return (await request(name, payload, signal)).json();
}

export async function bytes(name, payload, signal) {
  return (await request(name, payload, signal)).arrayBuffer();
}

const images = new Map();
let pending = Promise.resolve();

export function cover(feed) {
  const tile = document.createElement('span');
  tile.className = 'cover';
  tile.setAttribute('aria-hidden', 'true');
  tile.textContent = Array.from(feed.title.trim())[0] || '?';
  const key = feed.id;
  if (!images.has(key)) {
    // Leave the listener free for audio and controls, even with a large library.
    const image = pending.then(async () => {
      const response = await request('cover', { feed: key });
      return response.blob();
    }).catch(() => null);
    pending = image.then(() => {});
    images.set(key, image);
    if (images.size > 64) images.delete(images.keys().next().value);
  }
  images.get(key).then(blob => {
    if (!blob || !tile.isConnected) return;
    const img = new Image();
    img.alt = '';
    const url = URL.createObjectURL(blob);
    img.onload = () => {
      URL.revokeObjectURL(url);
      tile.replaceChildren(img);
    };
    img.onerror = () => URL.revokeObjectURL(url);
    img.src = url;
  });
  return tile;
}
