#!/bin/bash
# 重新生成介绍文章的配图 assets/images/blog-intro/*.png（会覆盖，每次画面都不同）。
# 用法: bash scripts/gen-blog-intro.sh [cover|snapshot|branch|conflict …]，不写就全部生成；需要 gemini-api。
set -e
cd "$(dirname "$0")/.."
OUT=assets/images/blog-intro
mkdir -p "$OUT"

STYLE="Handmade claymation style matching the reference image: soft matte polymer clay, rounded chunky shapes, subtle fingerprints and tiny tool marks, gentle bevels, soft studio light from the upper left, soft contact shadows, playful and premium. Same palette as the reference: coral orange, creamy white and teal on one seamless light cyan clay background. Wide editorial illustration, generous empty space around the subject, clean uncluttered composition. Screens, folders and cards are blank with no letters, numbers or logos. Use the reference only for material, colors and folder shape, not for its composition."
COMMON="High detail, cohesive palette, subject fully inside the frame. No text, no watermark, no border, no frame."

prompt() {
  case "$1" in
    cover) echo "A clay laptop on the left and a clay desktop monitor with a keyboard on the right, facing the viewer. Each blank screen shows the same small coral orange folder in relief. A smooth teal clay ribbon loops between the two computers as two curved arrows, one going each way, forming one continuous sync loop." ;;
    snapshot) echo "A left to right story in three parts. Left: an open coral orange folder with a few blank paper sheets, and beside it a small cream toy camera on a tripod seen from behind and slightly from the side, its lens clearly pointing at the folder, taking its picture. Middle: a teal clay tube running to the right with a small closed padlock on top and one blank photo card visible inside through a window in the tube. Right: an open creamy white folder with the blank photo card sliding into it from the tube." ;;
    branch) echo "Two identical small clay trees side by side in cream pots, each with a teal trunk that forks into exactly three branches. On both trees a small coral orange bird sits on the same matching branch, the right one just landing with its wings open, so the two trees mirror the same choice." ;;
    conflict) echo "Two clay hands, one coral orange and one creamy white, each calmly holding a blank paper card toward the center from opposite sides. Between them stands a small teal clay signpost with two blank arrow boards, one pointing left and one pointing right, suggesting a choice to make. Both cards are intact and not touching." ;;
    *) echo "没有这张图：$1" >&2; return 1 ;;
  esac
}

[ $# -gt 0 ] || set -- cover snapshot branch conflict
pids=()
for id in "$@"; do
  subject=$(prompt "$id")
  gemini-api image "$subject $STYLE $COMMON" -m gemini-nano-banana-3 -i app/assets/icon-clay.png \
    --aspect-ratio 16:9 --image-size 2K --output-mime-type image/png --out "$OUT/$id.png" &
  pids+=($!)
done
failed=0
for p in "${pids[@]}"; do wait "$p" || failed=1; done
exit $failed
