// Illustrate a new, uncached LFS object and an Xet store that already has
// the matching chunks. The comparison excludes protocol and packing overhead.
export function transferExample(sizeGiB: number, matchedPercent: number) {
  const reused = (sizeGiB * matchedPercent) / 100
  return { lfs: sizeGiB, xet: sizeGiB - reused, reused }
}
