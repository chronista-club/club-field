-- R-Peek Chains: 常駐を止めて、LaunchAgent・退避した実行ファイル・ログを消す（`field remove`）。
--
-- 退避した実行ファイル（~/.local/share/club-field/bin/field）があればそれを、無ければ
-- target/release/field を、それも無ければ `cargo run --release` を呼ぶ。
local script = [[
set -eu
bin="$HOME/.local/share/club-field/bin/field"
if [ -x "$bin" ]; then
  exec "$bin" remove
fi
if [ -x target/release/field ]; then
  exec target/release/field remove
fi
exec cargo run --release --bin field -- remove
]]

return {
  id = "field:remove",
  label = "Field Remove",
  description = "常駐を止めて、LaunchAgent・退避した実行ファイル・ログを消す",
  slot = "club-field",
  phases = {
    { id = "remove", label = "Remove", cmd = { "/bin/sh", "-c", script } },
  },
}
