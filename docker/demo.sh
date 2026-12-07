#!/bin/sh
# Runs `pandora init`, `repo`, `download` and `install` for real against a local fake
# release site, inside a throwaway container with Pandora's default folders:
#   docker run --rm --network none pandora-demo
set -u
D="$HOME/demo"
mkdir -p "$D/site"
export NO_COLOR=1 PANDORA_GIT_NAME=Demo PANDORA_GIT_EMAIL=demo@pandora.invalid
# Only for the `git` commands that stage the demo (a teammate's push); Pandora uses git2.
export GIT_AUTHOR_NAME=Teammate GIT_AUTHOR_EMAIL=teammate@pandora.invalid \
       GIT_COMMITTER_NAME=Teammate GIT_COMMITTER_EMAIL=teammate@pandora.invalid

# Fake release site: latest version, one build and its checksum.
cd "$D/site"
printf '<Latest><Version>v1.2.3</Version></Latest>' > versions.xml
printf 'payload' > app-1.2.3-linux-amd64.zip
sha256sum app-1.2.3-linux-amd64.zip > app-1.2.3-linux-amd64.zip.sha256
python3 -m http.server 8765 --bind 127.0.0.1 >/dev/null 2>&1 &
SERVER=$!
trap 'kill $SERVER' EXIT
sleep 1
cd "$D"
cp /demo/demo.json demo.json

show() { echo; echo "\$ $*"; "$@" 2>&1; echo "(exit $?)"; }
setup() { "$@" >/dev/null 2>&1; }

show pandora init
show cat "$HOME/.profile"
show sh -lc 'echo "PATH=$PATH"'

show pandora repo init my-repo
# Publish the repository, then let a teammate add another app upstream.
setup git clone --bare my-repo published.git
setup git -C my-repo remote add origin "$D/published.git"
setup git -C my-repo fetch origin
setup git -C my-repo branch --set-upstream-to "origin/$(git -C my-repo branch --show-current)"
setup git clone published.git teammate
cp demo.json teammate/manifests/other.json
setup git -C teammate add manifests/other.json
setup git -C teammate commit -m "chore: added other"
setup git -C teammate push

show pandora repo add demo.json --root my-repo
show pandora repo check --root my-repo
show pandora repo update --root my-repo
show pandora repo update --root my-repo
show git -C my-repo log --format='%h %an: %s'
show git -C my-repo show --format= HEAD
show pandora repo check --root my-repo -f json -o report.json
show cat report.json
show pandora repo register "$D/my-repo"
show pandora repo list
show pandora search
show pandora download demo
show pandora download demo
show pandora cache
show pandora install my-repo/demo
show pandora list
show pandora repo rm my-repo
show pandora repo list
show find "$HOME/.pandora" -maxdepth 3 -not -path '*/repos/*'
show pandora self uninstall --yes
show tail -5 "$HOME/.profile"
