#!/usr/bin/env bash
# Called by .github/workflows/pages.yml after scripts/build-site.sh: the site moved from
# parassharmaa.github.io/kumoba to kumoba.dev, so GitHub Pages serves only redirects. For every
# page Next.js prerendered this writes a stub at the page's old GitHub Pages path that sends the
# reader to the same page on kumoba.dev, keeping the query and hash, plus a 404.html that does the
# same for any other /kumoba/ path.
#   scripts/build-site-redirects.sh <site/.next/server/app> <output directory>
set -euo pipefail
app=${1:?usage: build-site-redirects.sh <site/.next/server/app> <output directory>}
out=${2:?usage: build-site-redirects.sh <site/.next/server/app> <output directory>}
site=https://kumoba.dev
[[ -f "$app/index.html" ]] || { echo "$app has no index.html; build the site first" >&2; exit 1; }
mkdir -p "$out"

stub() {
  local target=$1
  cat <<HTML
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>kumoba has moved to kumoba.dev</title>
<meta name="robots" content="noindex">
<link rel="canonical" href="$target">
<meta http-equiv="refresh" content="0; url=$target">
<script>location.replace("$target" + location.search + location.hash)</script>
</head>
<body>
<p>kumoba has moved to <a href="$target">$target</a>.</p>
</body>
</html>
HTML
}

count=0
while IFS= read -r file; do
  route=${file#"$app"/}
  route=${route%.html}
  case "$route" in
    _* | */_*) continue ;;
    index) path="" old=index.html ;;
    ja) path=ja old=ja/index.html ;;
    *) path=$route old=$route.html ;;
  esac
  mkdir -p "$out/$(dirname "$old")"
  stub "$site${path:+/$path}" > "$out/$old"
  count=$((count + 1))
done < <(find "$app" -name '*.html' | sort)

cat > "$out/404.html" <<HTML
<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>kumoba has moved to kumoba.dev</title>
<meta name="robots" content="noindex">
<script>
var path = location.pathname.replace(/^\/kumoba(\/|$)/, "/").replace(/\.html$/, "").replace(/\/index$/, "/").replace(/(.)\/$/, "\$1");
location.replace("$site" + (path === "/" ? "" : path) + location.search + location.hash);
</script>
</head>
<body>
<p>kumoba has moved to <a href="$site/">kumoba.dev</a>.</p>
</body>
</html>
HTML
echo "wrote $count redirect stubs and 404.html to $out"
