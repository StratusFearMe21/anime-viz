# Oscili processing on Capybara

The processor runs on demand as a transient Docker container on Capybara’s
Ubuntu WSL host. It runs the native `oscili-bevy process` command with CUDA
available. One job runs at a time through the existing SSH connection.
Capybara's worker environments use CUDA 13.0 wheels.

## Use

From the Mac checkout, run:

```sh
tools/capybara/fetch-song 'Fight Through the Pain (feat. Sullivan King)'
```

The command uses the configured `capy-wsl` SSH connection and prints the local
FLAC path. Find the track in Oscili’s **Songs** menu, or choose the printed
FLAC in **File → Play…**. The command accepts an exact title from the prepared
catalog or a saved ID, which maps to
`saved/<id>.m4a`. You can also pass a quoted path relative to the server’s
music directory. On Capybara itself, run
`$HOME/.local/bin/oscili-process fight-through-the-pain` to export the pair
without copying it to the Mac.

Capybara keeps intermediate stems and application caches in
`~/.local/share/oscili/runtime`. Completed pairs appear under
`C:\Gab\runtime\oscili\library`. A digest in each export’s folder name keeps
different recordings of the same song separate. Repeated requests reuse
completed exports. A failed job can be retried with the same command.

## Install or update

Use Capybara’s existing Linux Docker Engine with NVIDIA GPU support. Put an
Oscili checkout with the pinned `tools/tsumugi` submodule initialized on WSL.
From its root, run:

```sh
mkdir -p "$HOME/.local/share/oscili/docker-config" "$HOME/.local/bin"
DOCKER_CONFIG="$HOME/.local/share/oscili/docker-config" \
  docker build -f tools/capybara/Dockerfile -t oscili-process:local .
install -m 755 tools/capybara/oscili-process "$HOME/.local/bin/oscili-process"
```

The separate Docker configuration uses public base images and avoids relying
on Docker Desktop’s Windows credential helper. The launcher uses Capybara’s
existing Docker engine and mounts the music library read-only. It also mounts
the existing `gab_models` volume read-only when available. Oscili copies the
Beat This! checkpoint only when its SHA-256 matches the model it expects. The
container installs its other dependencies and checkpoints into its own
runtime directory on demand.
