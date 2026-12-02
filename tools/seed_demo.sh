#!/bin/bash
set -u
B=http://127.0.0.1:18080
D=/root/onpaper/tools/testdata
rm -f /tmp/c.txt
PW=$(sed -n 2p /root/onpaper/data/initial-admin.txt)
curl -s -c /tmp/c.txt -o /dev/null -X POST -d "username=admin&password=$PW" $B/admin/login
CSRF=$(grep op_csrf /tmp/c.txt | awk '{print $7}')

echo '--- 现有文章 ---'
curl -s -b /tmp/c.txt $B/admin/posts | grep -oE '/admin/posts/[0-9a-z]+/edit' | cut -d/ -f4 | sort -u

# 删除测试文章
for id in $(curl -s -b /tmp/c.txt "$B/admin/posts" | grep -oE '/admin/posts/[0-9a-z]+/edit' | cut -d/ -f4 | sort -u); do
  TITLE=$(curl -s -b /tmp/c.txt "$B/admin/posts/$id/edit" | grep -oE 'name="title" value="[^"]*"' | head -1)
  case "$TITLE" in
    *安全与媒体测试*)
      echo "删除 $id ($TITLE)"
      curl -s -b /tmp/c.txt -o /dev/null -X POST -d "_csrf=$CSRF" "$B/admin/posts/$id/delete"
      ;;
  esac
done

# 草稿也删掉测试项
for id in $(curl -s -b /tmp/c.txt "$B/admin/posts?status=draft" | grep -oE '/admin/posts/[0-9a-z]+/edit' | cut -d/ -f4 | sort -u); do
  TITLE=$(curl -s -b /tmp/c.txt "$B/admin/posts/$id/edit" | grep -oE 'name="title" value="[^"]*"' | head -1)
  case "$TITLE" in
    *安全与媒体测试*) curl -s -b /tmp/c.txt -o /dev/null -X POST -d "_csrf=$CSRF" "$B/admin/posts/$id/delete" ;;
  esac
done

IMG=$(curl -s -b /tmp/c.txt -F "file=@$D/real.png" $B/admin/upload | sed -E 's/.*"url":"([^"]+)".*/\1/')
VID=$(curl -s -b /tmp/c.txt -F "file=@$D/clip.mp4" $B/admin/upload | sed -E 's/.*"url":"([^"]+)".*/\1/')
echo "img=$IMG"
echo "vid=$VID"

cat > /tmp/demo.md <<EOF
一篇文章里同时出现图片和视频时，最怕两件事：页面抖一下，视频拖不动。这篇就用来验证这两点。

## 图片：先占好位置再加载

下面这张图在渲染时就从文件头读出了宽高，直接写进 \`width\` / \`height\`，所以图片还没下载完，版面就已经撑开了，不会出现"文字被图片挤下去"的跳动。

![一张 800×600 的测试图]($IMG)

首屏之外的图片全部 \`loading="lazy"\`，滚动到附近才开始下载。点一下可以放大查看。

## 视频：能拖进度条才算能用

视频走的是 \`Range\` 请求，浏览器拖动进度条时只取需要的那一段，不会把整个文件重新下一次。

![一段演示视频]($VID)

服务端会返回 \`206 Partial Content\` 和 \`Content-Range\`，这是流媒体播放的前置条件。

## 一个对照表

| 场景 | 优化前 | 优化后 |
| --- | --- | --- |
| 图片加载 | 全部立即下载 | 首屏 1 张，其余懒加载 |
| 布局抖动 | 图片撑开时跳动 | 写入宽高，零抖动 |
| 视频拖动 | 不支持 Range | 206 分段响应 |
| 上传校验 | 只看扩展名 | 读文件头，伪造即拒绝 |
EOF

curl -s -b /tmp/c.txt -o /dev/null -w 'create: %{http_code}\n' -X POST \
  --data-urlencode "_csrf=$CSRF" \
  --data-urlencode 'title=正文里的图片与视频' \
  --data-urlencode 'slug=media-in-post' \
  --data-urlencode "content@/tmp/demo.md" \
  --data-urlencode 'tags=工程, 性能' \
  --data-urlencode 'excerpt=宽高预置、懒加载、Range 分段响应——三件小事决定了一篇文章读起来顺不顺。' \
  --data-urlencode 'status=published' \
  $B/admin/posts/save

sleep 1
curl -s -o /dev/null -w 'post: %{http_code}\n' $B/post/media-in-post
echo '--- 首页文章 ---'
curl -s $B/ | grep -oE 'post-card-title">[^<]*' | head -8
