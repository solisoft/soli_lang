set -euo pipefail
cd "$RUNNER_TEMP"
mkdir -p soli-bin
url="https://github.com/solisoft/soli_lang/releases/download/v$SOLI_VERSION/soli-linux-amd64.tar.gz"
curl -fsSL --retry 3 "$url" -o soli.tgz
curl -fsSL --retry 3 "$url.sha256" -o soli.sha256
echo "$(cat soli.sha256)  soli.tgz" | sha256sum -c -
curl -fsSL --retry 3 https://github.com/solisoft/solidb/releases/download/v3.8.0/solidb-linux-amd64.tar.gz -o solidb.tgz
echo "18982a67319f4a9675a04710e19b5be96670673ed89c85a375d420c9c40c7ba9  solidb.tgz" | sha256sum -c -
tar -xzf soli.tgz -C soli-bin soli
tar -xzf solidb.tgz -C soli-bin solidb
