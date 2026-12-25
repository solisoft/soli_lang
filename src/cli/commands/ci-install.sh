set -euo pipefail
cd "$RUNNER_TEMP"
mkdir -p soli-bin
url="https://github.com/solisoft/soli_lang/releases/download/v$SOLI_VERSION/soli-linux-amd64.tar.gz"
curl -fsSL --retry 3 "$url" -o soli.tgz
curl -fsSL --retry 3 "$url.sha256" -o soli.sha256
echo "$(cat soli.sha256)  soli.tgz" | sha256sum -c -
curl -fsSL --retry 3 https://github.com/solisoft/solidb/releases/download/v3.11.1/solidb-linux-amd64.tar.gz -o solidb.tgz
echo "3784d9a55d100fcfa69e84f66075b3f25e5e6cb970cf8bc3ac37f80dd8a9f46e  solidb.tgz" | sha256sum -c -
tar -xzf soli.tgz -C soli-bin soli
tar -xzf solidb.tgz -C soli-bin solidb
