/**
 * The `$format`s a string setting's value is held to: a color's hex and a
 * path's root, the shapes windhawk-core's `source meta --strict` holds a
 * declared default to. Their fields write only values in that shape, a stored
 * value in none is marked, and a YAML document that would put one there is
 * refused. A font family is only marked: a family the host does not list may
 * still be one the mod can use. Pure: no React or IPC.
 */

import { type InitialSettingItem } from '@app/webviewIPCMessages';
import { type ColorFormat, isColorFormat, isColorText } from './settingColors';

export type CheckedFormat = ColorFormat | 'filePath' | 'folderPath';

/**
 * The format a string leaf's value is held to, or undefined for none: a leaf
 * drawn as a dropdown or a decimal reads no string format, and the other
 * formats take any text.
 */
export function checkedFormat(
  item: Pick<InitialSettingItem, 'format' | 'options' | 'dynamicSelect' | 'float'>
): CheckedFormat | undefined {
  if (item.options || item.dynamicSelect || item.float) {
    return undefined;
  }
  const { format } = item;
  return isColorFormat(format) || format === 'filePath' || format === 'folderPath'
    ? format
    : undefined;
}

export function isFormatValue(format: CheckedFormat, text: string): boolean {
  return isColorFormat(format) ? isColorText(text, format) : isPathText(text);
}

// A drive root (`C:\`) or a UNC path (`\\server\share`), holding none of the
// characters Windows refuses in a path: `"`, `*`, `/`, `<`, `>`, `|`, `?`,
// U+0000 to U+001F, and a `:` past the drive's.
// eslint-disable-next-line no-control-regex
const ABSOLUTE_PATH = /^(?:[A-Za-z]:\\[^"*/<>:|?\u0000-\u001f]*|\\\\[^"*/<>:|?\u0000-\u001f]+)$/;

/**
 * Whether a path setting's text is an absolute Windows path, or the empty
 * text, which a mod reads as no path.
 */
export function isPathText(text: string): boolean {
  return text === '' || ABSOLUTE_PATH.test(text);
}

/**
 * The value a path field's text writes, or null for text that is none: the
 * text with its surrounding spaces dropped, then the double quotes around it
 * when it starts and ends with one (Explorer's "Copy as path" adds them), and
 * each `/` turned into the `\` Windows separates a path with, when what is
 * left is an absolute path or empty.
 */
export function readPathText(text: string): string | null {
  const trimmed = text.trim();
  const unquoted =
    trimmed.length >= 2 && trimmed.startsWith('"') && trimmed.endsWith('"')
      ? trimmed.slice(1, -1)
      : trimmed;
  const path = unquoted.replace(/\//g, '\\');
  return isPathText(path) ? path : null;
}

/**
 * Whether a font family name is one of `families`, ignoring case as Windows
 * matches a family name. The empty name, and any name while there is no list
 * to judge it by, counts as known.
 */
export function isKnownFontFamily(name: string, families: readonly string[]): boolean {
  if (name === '' || families.length === 0) {
    return true;
  }
  const folded = name.toLowerCase();
  return families.some((family) => family.toLowerCase() === folded);
}
