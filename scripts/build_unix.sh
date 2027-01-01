# Shared bootstrap for the macOS and Ubuntu entry points (Bash 3.2+).
fail() { echo "Jcowork: $*" >&2; exit 1; }

prepare_toolchain() {
  export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$PATH"
  prepare_rust &
  local rust_pid=$!
  prepare_node
  wait "$rust_pid"
}

prepare_rust() {
  if ! command -v rustup >/dev/null; then
    curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs |
      sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path
  fi
  # rust-toolchain.toml selects stable and its required components.
  cargo --version
  rustc --version
}

prepare_node() {
  local os arch cache archive temp
  case "$(uname -s)" in Darwin) os=darwin ;; Linux) os=linux ;; esac
  case "$(uname -m)" in
    arm64|aarch64) arch=arm64 ;;
    x86_64) arch=x64 ;;
    *) fail "Unsupported architecture: $(uname -m)" ;;
  esac
  cache="$HOME/.cache/jcowork/node24-$os-$arch"
  if ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 24 ? 0 : 1)' 2>/dev/null || ! command -v npm >/dev/null; then
    if [[ ! -x "$cache/bin/node" || ! -x "$cache/bin/npm" ]]; then
      temp=$(mktemp -d)
      (
        cd "$temp"
        url=https://nodejs.org/dist/latest-v24.x
        curl -fsSLO "$url/SHASUMS256.txt"
        archive=$(awk -v suffix="-$os-$arch.tar.gz" 'substr($2,length($2)-length(suffix)+1)==suffix {print $2}' SHASUMS256.txt)
        [[ "$archive" =~ ^node-v24\.[0-9]+\.[0-9]+-$os-$arch\.tar\.gz$ ]] || fail "Node archive not found"
        curl -fsSLO "$url/$archive"
        awk -v name="$archive" '$2==name' SHASUMS256.txt > checksum
        if [[ "$os" == darwin ]]; then shasum -a 256 -c checksum; else sha256sum -c checksum; fi
        mkdir -p "$cache"
        tar -xzf "$archive" --strip-components=1 -C "$cache"
      )
      rm -rf -- "$temp"
    fi
    export PATH="$cache/bin:$PATH"
  fi
  node --version
  npm --version
}
