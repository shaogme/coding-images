# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/rust-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN set -eu; \
    check_version() { \
        program="$1"; expected="$2"; shift 2; \
        output="$("$@")" || { status=$?; printf 'Version probe for %s failed with status %s\n' "$program" "$status" >&2; return "$status"; }; \
        actual="$(printf '%s\n' "$output" | grep -Eo '(^|[^[:alnum:].])v?[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.-]+)?([^[:alnum:].]|$)' | head -n 1 | sed -E 's/^[^0-9]*//; s/[^0-9A-Za-z.+-]*$//')"; \
        if [ "$actual" != "$expected" ]; then \
            printf 'Version mismatch for %s: expected %s, got %s\n' "$program" "$expected" "${actual:-unrecognized}" >&2; \
            return 1; \
        fi; \
    }; \
    nix profile add nixpkgs#gnutar nixpkgs#gzip nixpkgs#xz nixpkgs#findutils; \
    toolchains="$(nix build --impure --no-link --print-out-paths --file /tmp/coding-tooling/rust.nix wasmToolchains)"; \
    nix profile add "$toolchains"; \
    export BINSTALL_NO_CONFIRM=true BINSTALL_DISABLE_TELEMETRY=true; \
    case "$(uname -m)" in \
        x86_64|amd64) target_arch=x86_64 ;; \
        aarch64|arm64) target_arch=aarch64 ;; \
        *) echo "Unsupported target architecture: $(uname -m)" >&2; exit 2 ;; \
    esac; \
    jq -r '.tools | to_entries[] | select((.key == "wasm-pack" or .key == "wasm-bindgen-cli" or .key == "wasmi_cli") and .value.provider == "cargo-binstall") | [.value.crate, .value.version, (.value.strategies | join(",")), .value.targetLibc, (.value.binstall.pkgUrl // ""), (.value.binstall.pkgFmt // ""), (.value.binstall.binDir // "")] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r crate version strategies target_libc pkg_url pkg_fmt bin_dir; do \
        target="${target_arch}-unknown-linux-${target_libc}"; \
        if [ -n "$pkg_url" ]; then \
            cargo-binstall --target "$target" --strategies "$strategies" --pkg-url "$pkg_url" --pkg-fmt "$pkg_fmt" --bin-dir "$bin_dir" --root /usr/local "${crate}@${version}"; \
        else \
            cargo-binstall --target "$target" --strategies "$strategies" --root /usr/local "${crate}@${version}"; \
        fi; \
    done; \
    jq -r '.tools | to_entries[] | select(.key == "wasm-pack" or .key == "wasm-bindgen-cli" or .key == "wasmi_cli") | [.key, .value.version, (.value.commands | join(","))] | @tsv' /tmp/coding-tooling/rust-tools.lock.json | \
    while IFS="$(printf '\t')" read -r name version commands; do \
        IFS=,; \
        for command in $commands; do \
            check_version "$command" "$version" "$command" --version; \
        done; \
        unset IFS; \
    done

# Install WebAssembly and headless browser testing packages via nix profile.
RUN nix profile add \
        nixpkgs#fontconfig.bin \
        nixpkgs#fontconfig.out \
        nixpkgs#dejavu_fonts \
        nixpkgs#mesa \
        nixpkgs#firefox \
        nixpkgs#geckodriver

# Configure fontconfig and silent Firefox headless preferences via enterprise policies.
RUN set -eu; \
    mkdir -p /etc/fonts; \
    if [ -d /nix/var/nix/profiles/default/etc/fonts ]; then \
        fontconfig_dir=/nix/var/nix/profiles/default/etc/fonts; \
    elif [ -d /root/.nix-profile/etc/fonts ]; then \
        fontconfig_dir=/root/.nix-profile/etc/fonts; \
    else \
        echo 'fontconfig configuration is missing from the Nix profile' >&2; \
        exit 1; \
    fi; \
    cp -rL "$fontconfig_dir/." /etc/fonts/; \
    test -s /etc/fonts/fonts.conf; \
    fc-cache -f -v; \
    fc-match sans-serif >/dev/null; \
    mkdir -p /etc/firefox/policies; \
    { \
        echo '{'; \
        echo '  "policies": {'; \
        echo '    "DisableTelemetry": true,'; \
        echo '    "DisableFirefoxStudies": true,'; \
        echo '    "DisablePocket": true,'; \
        echo '    "DisableFeedbackCommands": true,'; \
        echo '    "Preferences": {'; \
        echo '      "app.normandy.enabled": false,'; \
        echo '      "app.normandy.api_url": "",'; \
        echo '      "app.shield.optoutstudies.enabled": false,'; \
        echo '      "datareporting.healthreport.uploadEnabled": false,'; \
        echo '      "datareporting.policy.dataSubmissionEnabled": false,'; \
        echo '      "toolkit.telemetry.enabled": false,'; \
        echo '      "toolkit.telemetry.unified": false,'; \
        echo '      "services.settings.server": "",'; \
        echo '      "browser.safebrowsing.blockedURIs.enabled": false,'; \
        echo '      "browser.safebrowsing.downloads.enabled": false,'; \
        echo '      "browser.safebrowsing.malware.enabled": false,'; \
        echo '      "browser.safebrowsing.phishing.enabled": false,'; \
        echo '      "browser.search.suggest.enabled": false,'; \
        echo '      "signon.rememberSignons": false'; \
        echo '    }'; \
        echo '  }'; \
        echo '}'; \
    } > /etc/firefox/policies/policies.json

COPY .config/dev-env.toml /etc/dev-env/profiles.d/40-coding-images-rust-wasm.toml
RUN rm -f /etc/dev-env/default-profile && printf 'coding-images-rust-wasm\n' > /etc/dev-env/default-profile
