#!/bin/sh
set -eu

version="${1:-}"
notes_source="${2:-status.md}"

if [ -z "$version" ]; then
    version=$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)
fi

if [ -z "$version" ]; then
    echo "error: could not determine version" >&2
    exit 1
fi

whats_new=""
if [ -f "$notes_source" ]; then
    whats_new=$(awk -v heading="### Release v${version}" '
        $0 == heading { in_section = 1; next }
        in_section && /^##/ { exit }
        in_section { lines[++n] = $0 }
        END {
            start = 1
            while (start <= n && lines[start] ~ /^[[:space:]]*$/) start++
            end = n
            while (end >= start && lines[end] ~ /^[[:space:]]*$/) end--
            for (i = start; i <= end; i++) print lines[i]
        }
    ' "$notes_source")
fi

cat <<EOF
LaunchBear ${version} — offline-first Minecraft: Java Edition launcher. Fill the cache once, then start Minecraft or a local Paper/Vanilla server with no account and no network.
EOF

if [ -n "$whats_new" ]; then
    printf '\n### What'\''s new in v%s\n\n%s\n' "$version" "$whats_new"
fi

cat <<EOF

### Download

| System | File |
| :--- | :--- |
| Debian, Ubuntu, Mint | \`launchbear_${version}_amd64.deb\` |
| Fedora, openSUSE | \`launchbear-${version}-1.x86_64.rpm\` |
| Arch, CachyOS, Manjaro | \`launchbear-${version}-1-x86_64.pkg.tar.zst\` |
| Windows 10 and 11 | \`launchbear-${version}-windows-x86_64.zip\` |

### Install

\`\`\`sh
sudo apt install ./launchbear_${version}_amd64.deb
sudo dnf install ./launchbear-${version}-1.x86_64.rpm
sudo pacman -U ./launchbear-${version}-1-x86_64.pkg.tar.zst
\`\`\`

Arch and CachyOS: \`pacman -U\` needs the path of the file. Check the name first:

\`\`\`sh
ls -l ~/Downloads/*launchbear*
sudo pacman -U ~/Downloads/launchbear-${version}-1-x86_64.pkg.tar.zst
\`\`\`

Do not put \`--\` after \`-U\`. pacman answers \`invalid option -- '-'\`. A wrong folder or name gives \`could not find or read package\`.

On Windows, unpack the zip and run \`mc-offline-gui.exe\`. Windows may warn that the program is unsigned: press **More info**, then **Run anyway**.

Each package holds \`mc-offline\` (the command line), \`mc-offline-gui\` (the window), a menu entry named LaunchBear, the icon and the licence.

### Checks

\`\`\`sh
sha256sum -c SHA256SUMS --ignore-missing
\`\`\`

### First steps

\`\`\`sh
mc-offline versions                                  # what Mojang offers
mc-offline sync --version 1.21.11                    # download once, while online
mc-offline launch                                    # start the game, offline
mc-offline server setup --kind paper --version 1.21.4 --accept-eula
mc-offline server start                              # run a local Paper server
\`\`\`
EOF
