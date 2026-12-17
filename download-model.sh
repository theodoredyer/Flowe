#!/usr/bin/env bash
# Downloads the int8 Parakeet TDT 0.6B v2 ONNX export (~650 MB) into ~/.local/share/flowe/model.
# Flowe looks for the model there.
set -euo pipefail
dir="${XDG_DATA_HOME:-$HOME/.local/share}/flowe/model"
base="https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/resolve/main"
mkdir -p "$dir"
for f in vocab.txt decoder_joint-model.int8.onnx encoder-model.int8.onnx; do
    if [[ -e "$dir/$f" ]]; then echo "already have $f"; continue; fi
    echo "downloading $f ..."
    # Into .part first (and resumable), so an interrupted download is never mistaken for the model.
    curl -fL --retry 3 -C - -o "$dir/$f.part" "$base/$f"
    mv "$dir/$f.part" "$dir/$f"
done
echo "done -> $dir"
