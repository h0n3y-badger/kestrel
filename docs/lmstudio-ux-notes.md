# LM Studio UX: what to learn from (public docs and changelogs only)

These notes come only from LM Studio's public docs, blog and changelogs. Nothing from the app's
binaries or code was used. This is input for an original design, not a spec to copy.

## Worth adopting (in our own form)
- **Load settings vs chat settings.** LM Studio keeps load-time settings (context, offload, KV type)
  as per-model defaults. Sampling settings and the system prompt are presets applied per chat.
  It never documents which source wins. We make the precedence chain explicit and show it next to
  each value:
  model default → preset → chat override.
- **Live memory estimate** next to the context and offload controls. It warns instead of blocking,
  with a visible override and an "estimate only" dry run.
- **Fit badges per quant** in the download picker (fits / partial / too big), measured against a
  budget the user can adjust, with room kept free for the KV cache. LM Studio users are asking for
  exactly this (their public issue #2299).
- **Offload in layers.** Expose a layer count (`num_gpu`) with the estimate beside it. Their
  percentage slider collapses ratios to layers in confusing ways.
- **Tool-call approval cards** that stream the arguments while they generate. Our spec is stricter:
  no "always allow" for writes or shell commands.
- **Thinking block.** Collapsible, streams live, an option to auto-expand, and copying a message
  leaves the thinking out.
- **Reasoning controls only where the model supports them.** Show them as typed controls driven by
  the model's capabilities (Ollama's `/api/show` `thinking.values`).
- **Regenerate keeps every version** (page through them). Branch from any message.
- **Small things:**
  - a context-fullness meter;
  - a token counter in the input box;
  - find-in-chat that also searches thinking;
  - export to Markdown.
- **Download panel:** speed and ETA for each download, resumable.

## Avoid
- Their names, iconography, colour scheme and layout. This includes the left icon rail plus the
  right config sidebar, and terms such as "Discover", "My Models" and "Mission Control".
- Their preset or Hub JSON formats. Use our own schema.
- Their undocumented precedence between per-model, preset and per-chat settings.

## Unverified (not on any public page)
- The wording of their offload badges.
- Their guardrail levels.
- Their download queue behaviour.
- What the model is told when a tool call is denied.
