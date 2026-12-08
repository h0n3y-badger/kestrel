<script>
  // Engagement topology: the operator's machine on the left, each discovered /
  // in-scope host on the right, an edge between them. Host colour = the worst
  // finding on it; a bare scope target with no host yet is drawn faintly.
  import { severityColor, worstSeverityFor } from './pentest.js';

  let { hosts = [], findings = [], targets = [], onpick } = $props();

  // Nodes: every mapped host, plus scope targets not yet matched to a host.
  let nodes = $derived.by(() => {
    const out = hosts.map((h) => ({
      key: h.host,
      host: h.host,
      label: h.label || '',
      role: h.role || '',
      os: h.os || '',
      status: h.status || 'up',
      services: h.services || [],
      mapped: true,
      sev: worstSeverityFor(h.host, findings),
    }));
    for (const t of targets) {
      if (!out.some((n) => n.host === t || n.host.includes(t) || t.includes(n.host))) {
        out.push({ key: `t:${t}`, host: t, label: 'scope target', role: '', os: '', status: 'pending', services: [], mapped: false, sev: null });
      }
    }
    return out;
  });

  const W = 460;
  const ROW = 76;
  const TOP = 20;
  const opX = 70;
  const hostX = 300;
  const boxW = W - hostX - 14;
  let height = $derived(Math.max(170, TOP * 2 + Math.max(1, nodes.length) * ROW));
  let opY = $derived(height / 2);
  const rowY = (i) => TOP + ROW / 2 + i * ROW;
  const sevW = (sev) => 16 + (sev?.length ?? 0) * 6;

  // Laptop glyph (same path as Icon "laptop"), drawn small inside the op node.
  const LAPTOP = 'M4 5a1 1 0 0 1 1-1h14a1 1 0 0 1 1 1v10H4ZM2 19h20l-1 2H3Z';
</script>

<div class="topo scroll">
  {#if !nodes.length}
    <div class="empty faint small">No hosts mapped yet. As the agent finds live hosts and open ports it will draw the map here.</div>
  {:else}
    <svg viewBox="0 0 {W} {height}" width="100%" {height} role="img" aria-label="Engagement topology">
      {#each nodes as n, i (n.key)}
        <path class="edge" class:pending={!n.mapped} d="M{opX + 26} {opY} C {(opX + hostX) / 2} {opY}, {(opX + hostX) / 2} {rowY(i)}, {hostX - 8} {rowY(i)}" />
      {/each}

      <!-- operator -->
      <g transform="translate({opX},{opY})">
        <circle class="op" r="26" />
        <g transform="translate(-12,-12) scale(1)" class="opico">
          <path d={LAPTOP} />
        </g>
        <text class="oplabel" y="42">This machine</text>
      </g>

      <!-- hosts -->
      {#each nodes as n, i (n.key)}
        <g class="node" class:pending={!n.mapped} transform="translate({hostX},{rowY(i) - 26})" onclick={() => onpick?.(n)} role="button" tabindex="0" onkeydown={(e) => (e.key === 'Enter' || e.key === ' ') && onpick?.(n)}>
          <rect width={boxW} height="52" rx="10" class="box" style="--sev:{n.sev ? severityColor(n.sev) : 'var(--line-3)'}" />
          <circle cx="16" cy="26" r="5" class="dot" class:down={n.status === 'down'} class:pending={!n.mapped} />
          <text class="h" x="30" y="22">{n.host}</text>
          <text class="s" x="30" y="39">{subtitle(n)}</text>
          {#if n.sev}
            <rect class="sevtag" x={boxW - 10 - sevW(n.sev)} y="9" width={sevW(n.sev)} height="16" rx="8" style="--sev:{severityColor(n.sev)}" />
            <text class="sevt" x={boxW - 10 - sevW(n.sev) / 2} y="21">{n.sev}</text>
          {/if}
        </g>
      {/each}
    </svg>
  {/if}
</div>

<script module>
  function subtitle(n) {
    if (!n.mapped) return 'awaiting recon';
    const bits = [n.role, n.os].filter(Boolean);
    if (n.services?.length) bits.push(`${n.services.length} service${n.services.length === 1 ? '' : 's'}`);
    return bits.join(' · ') || 'host';
  }
</script>

<style>
  .topo { position: relative; overflow: auto; height: 100%; }
  .empty { padding: 28px 18px; text-align: center; }
  svg { display: block; }
  .edge { fill: none; stroke: var(--line-3); stroke-width: 1.5; opacity: 0.7; }
  .edge.pending { stroke-dasharray: 3 4; opacity: 0.4; }
  .op { fill: var(--bg-4); stroke: var(--accent); stroke-width: 2; }
  .opico path { fill: none; stroke: var(--accent); stroke-width: 1.75; stroke-linecap: round; stroke-linejoin: round; }
  .oplabel { fill: var(--text-3); font-size: 11px; text-anchor: middle; }
  .node { cursor: pointer; }
  .box { fill: var(--bg-3); stroke: var(--sev); stroke-width: 1.5; }
  .node:hover .box { fill: var(--bg-4); }
  .node.pending .box { stroke-dasharray: 4 4; opacity: 0.85; }
  .dot { fill: #a6e3a1; }
  .dot.down { fill: var(--text-3); }
  .dot.pending { fill: var(--line-3); }
  .h { fill: var(--text); font-size: 13px; font-weight: 600; font-family: var(--mono, monospace); }
  .s { fill: var(--text-3); font-size: 11px; }
  .sevtag { fill: var(--sev); opacity: 0.22; }
  .sevt { fill: var(--sev); font-size: 10px; font-weight: 700; text-anchor: middle; text-transform: uppercase; letter-spacing: 0.3px; }
</style>
