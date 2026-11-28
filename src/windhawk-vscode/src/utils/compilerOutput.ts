// clang names a source it reads from stdin `<stdin>` in the locations its
// diagnostics carry, e.g. `<stdin>:687:6: error: ...`.

// The compiler output with each `<stdin>` location naming fileName instead.
export function renameStdinLocations(output: string, fileName: string) {
	return output.replaceAll('<stdin>:', `${fileName}:`);
}

export type SourceLocation = {
	// The location's offsets in the line of output, end exclusive.
	start: number;
	end: number;
	line: number;
	column?: number;
};

// The `fileName:line[:column]` locations in one line of compiler output. A name
// that continues a longer file name or path is another file, not fileName.
export function findSourceLocations(text: string, fileName: string): SourceLocation[] {
	const escapedName = fileName.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
	const pattern = new RegExp(`(?<![\\w.\\\\/-])${escapedName}:(\\d+)(?::(\\d+))?`, 'g');

	const locations: SourceLocation[] = [];
	for (let match = pattern.exec(text); match !== null; match = pattern.exec(text)) {
		locations.push({
			start: match.index,
			end: match.index + match[0].length,
			line: Number(match[1]),
			...(match[2] !== undefined && { column: Number(match[2]) }),
		});
	}
	return locations;
}

// The 1-based UTF-16 column in lineText of a clang column, which counts the
// line's UTF-8 bytes from 1. A column past the line's end is just past it.
export function characterColumn(lineText: string, byteColumn: number): number {
	return Buffer.from(lineText).subarray(0, byteColumn - 1).toString().length + 1;
}
