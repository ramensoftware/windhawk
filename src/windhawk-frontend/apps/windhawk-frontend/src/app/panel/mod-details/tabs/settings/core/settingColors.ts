/**
 * The text a color setting holds, and the hex the picker speaks.
 *
 * A `$format: colorRgb` setting stores `#RRGGBB` and a `colorArgb` one
 * `#AARRGGBB` - alpha first, the layout the mods reading a color already parse.
 * The picker (react-colorful) speaks CSS hex instead: `#rrggbb` and
 * `#rrggbbaa`, alpha last. These two functions are the whole of the
 * conversion, so the control on either side of them deals in one spelling.
 *
 * Reading is lenient and writing strict, on purpose: a value a user typed or a
 * mod shipped without the `#`, in lowercase or as a shorthand still draws its
 * swatch, and the picker - and the field, tidying what was typed into it -
 * writes uppercase with the `#` in the layout above, so a mod adopting a color
 * format has one spelling to parse. Pure: no React or DOM.
 */

export type ColorFormat = 'colorRgb' | 'colorArgb';

const COLOR_DIGITS: Record<ColorFormat, number> = {
  colorRgb: 6,
  colorArgb: 8,
};

/**
 * A format's layout as a hint names it.
 */
export const COLOR_LAYOUT: Record<ColorFormat, string> = {
  colorRgb: '#RRGGBB',
  colorArgb: '#AARRGGBB',
};

/**
 * Whether a `$format` names one of the color formats this front-end draws.
 */
export function isColorFormat(format: string | undefined): format is ColorFormat {
  return format === 'colorRgb' || format === 'colorArgb';
}

function isHexDigits(digits: string, count: number): boolean {
  return digits.length === count && /^[0-9a-fA-F]+$/.test(digits);
}

/**
 * Whether a setting's text is a value of the format: `#` and the layout's hex
 * digits in either case, or the empty text, which a mod reads as no color.
 */
export function isColorText(text: string, format: ColorFormat): boolean {
  return text === '' || (text.startsWith('#') && isHexDigits(text.slice(1), COLOR_DIGITS[format]));
}

/**
 * The text a color field's text is tidied to: `#` and the layout's digits in
 * uppercase, the surrounding whitespace dropped and a shorthand spelled out.
 * Three digits are a color with each digit doubled (`123` is `#112233`), and on
 * the alpha layout that color opaque (`#FF112233`), as six digits are there
 * too; four are an alpha and a color doubled the same way. Text spelling no
 * color of the layout is returned as it is.
 */
export function tidyColorText(text: string, format: ColorFormat): string {
  const trimmed = text.trim();
  if (trimmed === '') {
    return '';
  }
  const digits = (trimmed.startsWith('#') ? trimmed.slice(1) : trimmed).toUpperCase();
  if (!/^[0-9A-F]+$/.test(digits)) {
    return text;
  }

  const doubled = (short: string) => short.replace(/./g, '$&$&');
  const opaque = format === 'colorArgb' ? 'FF' : '';
  switch (digits.length) {
    case 3:
      return '#' + opaque + doubled(digits);
    case 4:
      return format === 'colorArgb' ? '#' + doubled(digits) : text;
    case 6:
      return '#' + opaque + digits;
    case 8:
      return format === 'colorArgb' ? '#' + digits : text;
  }
  return text;
}

/**
 * The value a color field's text writes: the text tidied, when that is a value
 * of the format, or null.
 */
export function readColorText(text: string, format: ColorFormat): string | null {
  const tidied = tidyColorText(text, format);
  return isColorText(tidied, format) ? tidied : null;
}

/**
 * The picker's hex for a setting's text, read as the field tidies it, or null
 * for text that spells no color in the declared layout - an empty string, a
 * keyword, a digit count the layout has no reading for - which the swatch draws
 * as no color and the text field leaves as it is.
 */
export function colorTextToPicker(text: string, format: ColorFormat): string | null {
  const tidied = tidyColorText(text, format);
  if (tidied === '' || !isColorText(tidied, format)) {
    return null;
  }

  const hex = tidied.slice(1).toLowerCase();
  // AARRGGBB -> rrggbbaa.
  return '#' + (format === 'colorArgb' ? hex.slice(2) + hex.slice(0, 2) : hex);
}

/**
 * The text to store for a hex the picker produced: uppercase, with a `#`, in
 * the declared layout. The picker writes eight digits only for a translucent
 * color - an opaque one comes back as six even from the alpha picker - so an
 * absent alpha is the opaque one it stands for, and one the layout has no room
 * for is dropped: the stored text is always the declared width.
 */
export function pickerToColorText(hex: string, format: ColorFormat): string {
  const digits = hex.replace(/^#/, '').toUpperCase();
  const rgb = digits.slice(0, 6);
  if (format === 'colorRgb') {
    return '#' + rgb;
  }
  const alpha = digits.length >= 8 ? digits.slice(6, 8) : 'FF';
  return '#' + alpha + rgb;
}
