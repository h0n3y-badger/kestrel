// Where a sampling value comes from when the chat doesn't override it:
// preset → per-model settings → the model's own defaults.
export function inherited(k, { chat, presets = [], modelSettings, modelInfo }) {
  const preset = presets.find((p) => p.id === chat?.preset_id)?.value?.sampling ?? {};
  if (preset[k] != null) return [preset[k], 'preset'];
  if (modelSettings?.sampling?.[k] != null) return [modelSettings.sampling[k], 'model'];
  if (modelInfo?.defaults?.[k] != null) return [modelInfo.defaults[k], 'ollama'];
  return [null, 'ollama'];
}
