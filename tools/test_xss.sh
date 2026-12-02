#!/bin/bash
set -u
B=http://127.0.0.1:18080
D=/root/onpaper/tools/testdata
CSRF=$(grep op_csrf /tmp/c.txt | awk '{print $7}')
IMG=$(curl -s -b /tmp/c.txt -F "file=@$D/real.png" $B/admin/upload | sed -E 's/.*"url":"([^"]+)".*/\1/')
VID=$(curl -s -b /tmp/c.txt -F "file=@$D/clip.mp4" $B/admin/upload | sed -E 's/.*"url":"([^"]+)".*/\1/')
echo "img=$IMG vid=$VID"

cat > /tmp/content.md <<EOF
## 小标题

正常段落，带 **加粗** 和 [正常链接](https://example.com)。

![示例图片]($IMG)

![演示视频]($VID)

<script>alert(1)</script>
<img src=x onerror=alert(2)>
[坏链接](javascript:alert(3))
<iframe src="https://evil.com"></iframe>
<video src="$VID" onload="alert(4)" controls></video>

| 列 A | 列 B |
| --- | --- |
| 1 | 2 |
EOF

curl -s -b /tmp/c.txt -o /dev/null -w 'save:%{http_code}\n' -X POST \
  --data-urlencode "_csrf=$CSRF" \
  --data-urlencode 'title=安全与媒体测试' \
  --data-urlencode 'slug=sec-media-test' \
  --data-urlencode "content@/tmp/content.md" \
  --data-urlencode 'tags=测试' \
  --data-urlencode 'status=published' \
  $B/admin/posts/save

sleep 1
curl -s $B/post/sec-media-test > /tmp/t.html
echo '--- 危险内容检查（应全为 0）---'
for pat in 'onerror' 'javascript:' 'alert(1)' 'alert(3)' 'alert(4)' '<iframe' '<script'; do
  printf '%-14s ' "$pat"; grep -c "$pat" /tmp/t.html
done
echo '--- 正常内容检查 ---'
printf 'img-width: '; grep -o 'width="800" height="600"' /tmp/t.html | head -1
printf 'lazy-count: '; grep -o 'loading="lazy"' /tmp/t.html | wc -l
printf 'video-player: '; grep -o '<video class="md-video"[^>]*' /tmp/t.html | head -2
printf 'table: '; grep -c '<table' /tmp/t.html
printf 'bad-link-text: '; grep -o '坏链接' /tmp/t.html | head -1
printf 'progress-bar: '; grep -c 'progress-bar' /tmp/t.html
