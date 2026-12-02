# syntax=docker/dockerfile:1.7
ARG RUNTIME_PARENT_IMAGE=ghcr.io/shaogme/coding-images/rust-common:latest

FROM ${RUNTIME_PARENT_IMAGE} AS runtime

WORKDIR /workspace

COPY .build-tooling /tmp/coding-tooling

RUN set -eu; \
    /tmp/coding-tooling/rust-tool install \
      --config /tmp/coding-tooling/rust-tools.toml \
      --lock /tmp/coding-tooling/rust-tools.lock.json \
      --profile rust-wasm \
      --prefix /usr/local \
      --rustup-home /data/rustup; \
    /tmp/coding-tooling/rust-tool verify \
      --config /tmp/coding-tooling/rust-tools.toml \
      --lock /tmp/coding-tooling/rust-tools.lock.json \
      --profile rust-wasm \
      --prefix /usr/local \
      --rustup-home /data/rustup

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
