/**
 * The three kinds of mod id: a catalog mod (`x`), an external mod - a
 * submission waiting for review, listed by the external catalog
 * (`external@x`) - and a local mod, written on this machine (`local@x`).
 */

import {
  EXTERNAL_MOD_PREFIX,
  isExternalModId,
} from '@app/webviewIPCMessages';

const LOCAL_MOD_PREFIX = 'local@';

export { isExternalModId };

/**
 * Checks if a mod ID represents a local (user-created) mod.
 */
export function isLocalModId(modId: string): boolean {
  return modId.startsWith(LOCAL_MOD_PREFIX);
}

/**
 * Whether a mod ID names a mod of the Windhawk mod catalog, which is what has
 * versions, a changelog, reviews and a page on windhawk.net.
 */
export function isCatalogModId(modId: string): boolean {
  return !isLocalModId(modId) && !isExternalModId(modId);
}

/**
 * Extracts the display ID from a mod ID (removes the 'local@' or 'external@'
 * prefix if present).
 */
export function getDisplayModId(modId: string): string {
  if (isLocalModId(modId)) {
    return modId.slice(LOCAL_MOD_PREFIX.length);
  }
  if (isExternalModId(modId)) {
    return modId.slice(EXTERNAL_MOD_PREFIX.length);
  }
  return modId;
}

/**
 * The other member of a mod's family: `x` for `external@x`, and the reverse.
 * Null for a local mod, which is a developer's own copy and of no family.
 */
export function familyMemberOf(modId: string): string | null {
  if (isLocalModId(modId)) {
    return null;
  }
  return isExternalModId(modId)
    ? modId.slice(EXTERNAL_MOD_PREFIX.length)
    : EXTERNAL_MOD_PREFIX + modId;
}
