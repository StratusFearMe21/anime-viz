#!/bin/sh
file=""
copy="nil"

if [ -n "$1" ]; then
  copy="$1"
fi

if [ -n "$2" ]; then
  file="$2"
else
  file="dist/"
fi

echo "$file"
if [ -d "$file" ]; then
  if [ -d "$copy" ]; then
    cp "$copy"/*.slideshow "$copy"/*.pdf dist/
  fi

  find "$file" \
    -name "*.js" -o \
    -name "*.slideshow" -o \
    -name "*.pdf" -o \
    -name "*.ico" -o \
    -name "*.wasm" -o \
    -name "*.html" -o \
    -name "*.json" | parallel sh opt.sh "$copy" '{}'
else
  case `basename "$file"` in
  *.wasm)
      wasm-opt -O3 --enable-simd \
        --enable-bulk-memory \
        --enable-reference-types \
        --enable-multivalue \
        --enable-mutable-globals \
        --enable-sign-ext \
        --enable-nontrapping-float-to-int \
        --strip-debug \
        --strip-dwarf \
        "$file" -o "$file"
      ;;
  *)
  esac
  
  brotli -kf "$file"
  gzip -kf "$file"
fi
