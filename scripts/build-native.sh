#!/usr/bin/env bash
# Host build by default. Install cross targets with rustup first.
set -euo pipefail
case "${CARGO_TARGET_DIR:-}" in
  ""|/*|[A-Za-z]:/*|[A-Za-z]:\\*) ;;
  *) export CARGO_TARGET_DIR="${PWD%/}/$CARGO_TARGET_DIR" ;;
esac
cd "$(dirname "$0")/../native"
host=$(rustc -vV | sed -n 's/^host: //p')
[[ -n $host ]] || { echo "Unable to determine rustc host target" >&2; exit 1; }
if [[ $# == 0 ]]; then set -- "$host"; fi

windows_build() (
  # rustc uses dlltool for raw-dylib imports. Mixing GCC and LLVM import
  # libraries can link successfully and then crash at process startup.
  cc=$(command -v x86_64-w64-mingw32-gcc)
  dir=$(dirname "$cc")
  for tool in ar dlltool; do
    if [[ ! -x "$dir/x86_64-w64-mingw32-$tool" ]]; then
      echo "Install one complete GNU or LLVM MinGW toolchain under $dir" >&2
      exit 2
    fi
  done
  export CC_x86_64_pc_windows_gnu="$cc"
  export AR_x86_64_pc_windows_gnu="$dir/x86_64-w64-mingw32-ar"
  export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$cc"
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  # Keep the selected cargo and rustc when pinning dlltool.
  printf '#!/usr/bin/env bash\nexec %q "$@"\n' "$dir/x86_64-w64-mingw32-dlltool" > "$tmp/x86_64-w64-mingw32-dlltool"
  chmod +x "$tmp/x86_64-w64-mingw32-dlltool"
  export PATH="$tmp:$PATH"
  runtime=$("$cc" --print-libgcc-file-name)
  # Include the external toolchain in Cargo's fingerprint. No deleting a
  # user's target directory or reusing another toolchain's cached imports.
  stamp=$({ echo "$runtime"; "$cc" --version; x86_64-w64-mingw32-dlltool --version; } | cksum | awk '{print $1}')
  if [[ -n ${RUSTFLAGS:-} ]]; then
    export RUSTFLAGS="$RUSTFLAGS --cfg hydra_mingw_$stamp"
  else
    set -- "$@" --config "target.x86_64-pc-windows-gnu.rustflags=['--cfg','hydra_mingw_$stamp']"
  fi
  if [[ $runtime == *libclang_rt.builtins* ]]; then
    # LLVM-MinGW supplies these runtimes under their LLVM names.
    ln -s "$runtime" "$tmp/libgcc.a"
    ln -s "$("$cc" -print-file-name=libunwind.a)" "$tmp/libgcc_eh.a"
    cargo rustc "$@" -- -L "native=$tmp"
  else
    cargo build "$@"
  fi
)

# Rust records dependency paths in panic locations. Add to Cargo's target
# flags so remapping preserves project settings such as the static Windows CRT.
home=${HOME:-}
if [[ $host == *-windows-* ]]; then home=${USERPROFILE:-$home}; fi
home=${home//\\/\\\\}
home=${home//\"/\\\"}
for target in "$@"; do
  options=(--locked --release --target "$target" --bin hydra)
  if [[ -n $home ]]; then
    options+=(--config "target.$target.rustflags=[\"--remap-path-prefix=$home=/build\"]")
  fi
  case "$target" in
    "$host") cargo build "${options[@]}" ;;
    x86_64-apple-darwin|aarch64-apple-darwin)
      if [[ $host == aarch64-apple-darwin || $host == x86_64-apple-darwin ]]; then
        cargo build "${options[@]}"
      else
        echo "Unsupported cross target: $target" >&2
        exit 2
      fi
      ;;
    x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) cargo zigbuild "${options[@]}" ;;
    x86_64-pc-windows-gnu) windows_build "${options[@]}" ;;
    *) echo "Unsupported cross target: $target" >&2; exit 2 ;;
  esac
done
