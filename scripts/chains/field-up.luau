-- R-Peek Chains: 手元の field（`#studio` @ `[::1]:7879`）を launchd で常駐させる（`field up -d`）。
--
-- 退避した実行ファイル（~/.local/share/club-field/bin/field）があれば、ビルドせずにそれで起こす。
-- 無ければ `cargo build --release` して、`target/release/field up -d` で退避と常駐を一度に行う。
-- 作業ツリーの変更を常駐に入れたいときは、先に `field:remove` で退避を消してから起こす。
local script = [[
set -eu
bin="$HOME/.local/share/club-field/bin/field"
if [ -x "$bin" ]; then
  exec "$bin" up -d
fi
cargo build --release --bin field
exec target/release/field up -d
]]

return {
  id = "field:up",
  label = "Field Up",
  description = "手元の field #studio を [::1]:7879 で常駐させる（field up -d。退避した実行ファイルがあればビルドなし）",
  slot = "club-field",
  phases = {
    { id = "up", label = "Up (-d)", cmd = { "/bin/sh", "-c", script } },
  },
}
