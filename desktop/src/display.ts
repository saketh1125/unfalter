import type { DashboardSnapshot, DriveDetail } from './contracts';

const size = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });
const percent = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1, style: 'percent' });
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

export function formatPercent(value: number | null | undefined) {
  return value == null ? 'Unavailable' : percent.format(value / 100);
}

export function friendly(value: string) {
  return value.replaceAll('_', ' ').replace(/^./, (letter) => letter.toUpperCase());
}

export function displayHealth(drive?: DriveDetail) {
  return drive?.health ? friendly(drive.health) : 'Unavailable';
}

export function getVolume(snapshot?: DashboardSnapshot) {
  return snapshot?.check.data.observations.find((item) => item.metric_id === 'volume.available_ratio');
}
