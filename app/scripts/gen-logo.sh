#!/bin/bash
# 重新生成应用图标的原画 assets/icon-clay.png（会覆盖，每次画面都不同），之后运行 bun run icon。
# 用法: bash scripts/gen-logo.sh；需要 gemini-api。
set -e
cd "$(dirname "$0")/.."

SUBJECT="Two plump clay folders, one coral orange and one creamy white, slightly overlapping side by side, with one small circular two-arrow sync badge in teal clay pressed onto the front where they meet. Soft light cyan clay background."
STYLE="App icon artwork in a handmade claymation style: soft matte polymer clay, rounded chunky shapes, subtle fingerprints and tiny tool marks, gentle bevels, soft studio light from the upper left, soft contact shadows, playful and premium. The background is one seamless smooth clay surface that fills the whole square edge to edge, with no rounded corners and no tile outline. A single centered subject takes up about 65 percent of the frame with even margins, front view, a bold simple silhouette that stays readable at 32 pixels."
COMMON="High detail, cohesive palette, subject fully inside the frame. No text, no watermark, no border, no frame."

gemini-api image "$SUBJECT $STYLE $COMMON" -m gemini-nano-banana-3 \
  --aspect-ratio 1:1 --image-size 1K --output-mime-type image/png --out assets/icon-clay.png
