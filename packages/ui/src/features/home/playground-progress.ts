// Store only walkthrough preferences and completed views, scoped to the
// seeded repository ID so replays start fresh and other catalogs stay isolated.
export function readProgress(key: string) {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function storeProgress(key: string, value: string) {
  try {
    localStorage.setItem(key, value);
  } catch {
    // Private browsing may disable storage. Server-backed steps still work.
  }
}
