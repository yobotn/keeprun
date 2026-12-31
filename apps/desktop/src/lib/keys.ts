/** The key as a Latin letter or digit, so shortcuts work on every keyboard layout: on a Hebrew or
 * Russian one, `key` of the K key is another letter, and only `code` names the place. */
export function keyOf(e: KeyboardEvent): string {
  const key = e.key.toLowerCase();
  if (/^[a-z0-9]$/.test(key) || key.length > 1) return key;
  return /^(?:Key([A-Z])|Digit([0-9]))$/.exec(e.code)?.slice(1).find(Boolean)?.toLowerCase() ?? key;
}
