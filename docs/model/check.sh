#!/usr/bin/env bash
# field のモデルをまとめて確かめる。
#
#   docs/model/check.sh          # 全部
#   docs/model/check.sh auth     # 認可とロール境界（auth.qnt）だけ
#   docs/model/check.sh field    # 配達（field.qnt）だけ
#
# 配達は道のりの 7 通り、認可は入口の検査の 3 通りそれぞれについて、
# 場面の確かめ（quint test）と、性質の成否（quint run）を実行し、期待と突き合わせる。
# quint run はランダムな操作列を多数試す方式で、全状態の網羅ではない。
set -u

cd "$(dirname "$0")/../.."
WHICH=${1:-all}
case "$WHICH" in
  all|auth|field) ;;
  *) echo "使い方: docs/model/check.sh [auth|field]"; exit 2 ;;
esac
SAMPLES=${SAMPLES:-20000}
STEPS=${STEPS:-30}
# 認可のモデルは状態が小さいので、少ない試行で足りる
AUTH_SAMPLES=${AUTH_SAMPLES:-5000}
AUTH_STEPS=${AUTH_STEPS:-15}

quint() { bunx @informalsystems/quint@0.33.1 "$@"; }

failed=0

# 道具が動くかを先に確かめる（bunx の一時キャッシュが欠けると動かなくなる）
if ! quint --version >/dev/null 2>&1; then
  echo "quint が動かない。bunx の一時キャッシュが壊れている可能性がある。"
  echo "次を消してから、もう一度実行する:"
  echo "  \${TMPDIR}bunx-\$(id -u)-@informalsystems/quint@0.33.1"
  quint --version 2>&1 | grep -m1 -E "Error|error" || true
  exit 2
fi

# 期待: ok = 成り立つ / ng = 破れる（反例が見つかる）
# 列: 組み合わせ（モジュール）  性質  期待
FIELD_EXPECT="
dgramNaive         allInvariants      ng
dgramNaive         seenNeverGoesBack  ng
dgramNaive         quietMeansCurrent  ng
dgramNaive         backlogAtMostTwo   ng
dgramNaive         alwaysCurrent      ng
dgramDiscard       allInvariants      ng
dgramDiscard       seenNeverGoesBack  ok
dgramDiscard       quietMeansCurrent  ng
dgramDiscard       backlogAtMostTwo   ng
dgramDiscard       alwaysCurrent      ng
dgramDiscardLife   allInvariants      ok
dgramDiscardLife   seenNeverGoesBack  ok
dgramDiscardLife   quietMeansCurrent  ng
dgramDiscardLife   backlogAtMostTwo   ng
dgramDiscardLife   alwaysCurrent      ng
streamAll          allInvariants      ok
streamAll          seenNeverGoesBack  ok
streamAll          quietMeansCurrent  ok
streamAll          backlogAtMostTwo   ng
streamAll          alwaysCurrent      ng
streamLatest       allInvariants      ok
streamLatest       seenNeverGoesBack  ok
streamLatest       quietMeansCurrent  ok
streamLatest       backlogAtMostTwo   ok
streamLatest       alwaysCurrent      ng
streamLatestEcho   allInvariants      ok
streamLatestEcho   seenNeverGoesBack  ng
streamLatestEcho   quietMeansCurrent  ng
streamLatestEcho   backlogAtMostTwo   ok
streamLatestEcho   alwaysCurrent      ng
streamLatestMerge  allInvariants      ok
streamLatestMerge  seenNeverGoesBack  ok
streamLatestMerge  quietMeansCurrent  ok
streamLatestMerge  backlogAtMostTwo   ok
streamLatestMerge  alwaysCurrent      ng
"

AUTH_EXPECT="
enforced           stageProtected       ok
enforced           presenceIsolated     ok
enforced           relayStopsForbidden  ok
naiveRelay         stageProtected       ng
naiveRelay         presenceIsolated     ng
naiveRelay         relayStopsForbidden  ng
naiveOrigin        stageProtected       ng
naiveOrigin        presenceIsolated     ng
naiveOrigin        relayStopsForbidden  ok
"

# check <モデル> <期待の表> <試行の数> <手の数>
check() {
  local model=$1 table=$2 samples=$3 steps=$4
  local main inv expect out summary actual mark

  echo "== ${model}: 場面の確かめ =="
  for main in $(echo "$table" | awk 'NF && !seen[$1]++ { print $1 }'); do
    out=$(quint test "$model" --main="$main" 2>&1)
    summary=$(echo "$out" | grep -E "passing|failing" | tr '\n' ' ')
    # 「passing があり、failing が無い」ときだけ OK。出力が無いのは失敗として扱う
    if echo "$out" | grep -q "passing" && ! echo "$out" | grep -q "failing"; then
      echo "OK  $main  $summary"
    else
      failed=1
      echo "NG  $main  $summary"
      echo "$out" | tail -20
    fi
  done

  echo
  echo "== ${model}: 性質の成否（${samples} 本 × ${steps} 手）=="
  printf '%-4s %-18s %-20s %-6s %s\n' "" "組み合わせ" "性質" "期待" "結果"
  while read -r main inv expect; do
    [ -z "$main" ] && continue
    out=$(quint run "$model" --main="$main" --invariant="$inv" \
      --max-samples="$samples" --max-steps="$steps" 2>&1)
    if echo "$out" | grep -q "No violation found"; then
      actual=ok
    elif echo "$out" | grep -q "Invariant violated"; then
      actual=ng
    else
      actual=error
    fi
    if [ "$actual" = "$expect" ]; then mark=OK; else mark=NG; failed=1; fi
    printf '%-4s %-18s %-20s %-6s %s\n' "$mark" "$main" "$inv" "$expect" "$actual"
    [ "$actual" = "error" ] && echo "$out" | tail -8
  done <<< "$table"
  echo
}

[ "$WHICH" != field ] && check docs/model/auth.qnt "$AUTH_EXPECT" "$AUTH_SAMPLES" "$AUTH_STEPS"
[ "$WHICH" != auth ] && check docs/model/field.qnt "$FIELD_EXPECT" "$SAMPLES" "$STEPS"

if [ "$failed" = 0 ]; then
  echo "期待どおり"
else
  echo "期待と違う結果がある"
  exit 1
fi
