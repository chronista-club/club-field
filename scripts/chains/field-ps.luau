-- R-Peek Chains: 常駐の様子を表示する（`field ps`）。動いていても止まっていても exit 0。
--
-- 退避した実行ファイル（~/.local/share/club-field/bin/field）があればそれを、無ければ
-- target/release/field を、それも無ければ `cargo run --release` を呼ぶ。
local script = [[
set -eu
bin="$HOME/.local/share/club-field/bin/field"
if [ -x "$bin" ]; then
  exec "$bin" ps
fi
if [ -x target/release/field ]; then
  exec target/release/field ps
fi
exec cargo run --release --bin field -- ps
]]

return {
  id = "field:ps",
  label = "Field Ps",
  description = "常駐の様子（LaunchAgent・pid・退避した実行ファイル・ログ・QUIC で入れるか）。止まっていても成功",
  slot = "club-field",
  phases = {
    { id = "ps", label = "Ps", cmd = { "/bin/sh", "-c", script } },
  },
}
