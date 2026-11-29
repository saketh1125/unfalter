const size = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];

export function formatBytes(bytes: number | null | undefined) {
  if (bytes == null) return 'Unavailable';
  let unit = 0;
  while (bytes >= 1024 && unit < units.length - 1) {
    bytes /= 1024;
    unit += 1;
  }
  return `${size.format(bytes)} ${units[unit]}`;
}
