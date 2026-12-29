// Связывает решатель с нашим кодом. Возвращает JSON: { code?, n?, sig? } или { error }.
globalThis.require = (name) => (lib.lib ?? lib)[name];
globalThis.structuredClone ??= (value) => JSON.parse(JSON.stringify(value));

function prepare(player) {
  return jsc.default({ type: "player", player, requests: [], output_preprocessed: true }).preprocessed_player;
}

function solve(code, n, sig) {
  const found = {};
  Function("_result", code)(found);
  const run = (kind, value) => (value == null ? null : String(found[kind](value)));
  return JSON.stringify({ n: run("n", n), sig: run("sig", sig) });
}
