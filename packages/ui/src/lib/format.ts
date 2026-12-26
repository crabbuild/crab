export function short(oid: string) {
  return oid.slice(0, 7);
}
export function formatCount(count: number | bigint, noun: string) {
  return `${count.toLocaleString()} ${noun}${count === 1 || count === 1n ? "" : "s"}`;
}
export function formatBytes(bytes: number) {
  if (bytes < 1024) return `${bytes.toLocaleString()} bytes`;
  const units = ["KB", "MB", "GB", "TB", "PB"];
  const index = Math.min(
    Math.floor(Math.log(bytes) / Math.log(1024)) - 1,
    units.length - 1,
  );
  return `${(bytes / 1024 ** (index + 1)).toLocaleString(undefined, { maximumFractionDigits: 2 })} ${units[index]}`;
}
export function date(seconds: number) {
  return new Date(seconds * 1000).toLocaleDateString(undefined, {
    year: "numeric",
    month: "short",
    day: "numeric",
  });
}
export function relativeDate(seconds: number) {
  const elapsed = seconds - Date.now() / 1000;
  const intervals: Array<[Intl.RelativeTimeFormatUnit, number]> = [
    ["year", 365 * 24 * 60 * 60],
    ["month", 30 * 24 * 60 * 60],
    ["week", 7 * 24 * 60 * 60],
    ["day", 24 * 60 * 60],
    ["hour", 60 * 60],
    ["minute", 60],
  ];
  const formatter = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
  for (const [unit, duration] of intervals) {
    if (Math.abs(elapsed) >= duration)
      return formatter.format(Math.round(elapsed / duration), unit);
  }
  return formatter.format(Math.round(elapsed), "second");
}
