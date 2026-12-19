-- R-Peek Chains: 常駐を止めて LaunchAgent を外す（`field down`）。退避した実行ファイルとログは残す。
--
-- 退避した実行ファイル（~/.local/share/club-field/bin/field）があればそれを、無ければ
-- target/release/field を、それも無ければ `cargo run --release` を呼ぶ。
local script = [[
set -eu
bin="$HOME/.local/share/club-field/bin/field"
if [ -x "$bin" ]; then
  exec "$bin" down
fi
if [ -x target/release/field ]; then
  exec target/release/field down
fi
exec cargo run --release --bin field -- down
]]

return {
  id = "field:down",
  label = "Field Down",
  description = "常駐を止めて LaunchAgent を外す（退避した実行ファイルとログは残す）",
  slot = "club-field",
  phases = {
    { id = "down", label = "Down", cmd = { "/bin/sh", "-c", script } },
  },
}
