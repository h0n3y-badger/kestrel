export function gb(bytes, digits = 1) {
  if (bytes == null) return '–';
  if (bytes < 1e8) return (bytes / 1e6).toFixed(0) + ' MB';
  return (bytes / 1e9).toFixed(digits) + ' GB';
}

export function bytes(n) {
  if (n == null) return '–';
  if (n >= 1e9) return (n / 1e9).toFixed(2) + ' GB';
  if (n >= 1e6) return (n / 1e6).toFixed(1) + ' MB';
  if (n >= 1e3) return (n / 1e3).toFixed(0) + ' KB';
  return n + ' B';
}

export function rate(bps) {
  if (!bps) return '–';
  return bytes(bps) + '/s';
}

export function duration(secs) {
  if (secs == null) return '–';
  if (secs < 60) return `${Math.round(secs)} s`;
  if (secs < 3600) return `${Math.floor(secs / 60)} min ${Math.round(secs % 60)} s`;
  return `${Math.floor(secs / 3600)} h ${Math.round((secs % 3600) / 60)} min`;
}

export function ctxLabel(n) {
  if (!n) return 'auto';
  return n >= 1024 ? `${Math.round(n / 1024)}k` : String(n);
}

export function when(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  const today = new Date();
  return d.toDateString() === today.toDateString()
    ? d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    : d.toLocaleDateString([], { month: 'short', day: 'numeric' });
}
