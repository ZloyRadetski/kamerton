// Связывает решатель с нашим кодом. Возвращает JSON: { code?, n?, sig? } или { error }.
globalThis.require = (name) => (lib.lib ?? lib)[name];
globalThis.structuredClone ??= (value) => JSON.parse(JSON.stringify(value));

function prepare(player) {
  return jsc.default({ type: "player", player, requests: [], output_preprocessed: true }).preprocessed_player;
}

let cachedKey = null;
let cachedFound = null;

function solve(key, code, n, sig) {
  if (key == null || cachedKey !== key) {
    cachedKey = null;
    cachedFound = null;
    const found = {};
    Function("_result", code)(found);
    cachedKey = key;
    cachedFound = found;
  }
  const run = (kind, value) => (value == null ? null : String(cachedFound[kind](value)));
  return JSON.stringify({ n: run("n", n), sig: run("sig", sig) });
}
