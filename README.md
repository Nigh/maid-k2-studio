# Maid K2 Studio

用同一个 **K2-3481** 音色朗读中文、日语和英语。工作台和 HTTP API 共用本地 CPU 推理引擎，无需 GPU 或云端语音服务。中文和英语使用 Tiny Voca，日语使用 Chibi TTS。需要多音色或声音克隆时，可使用 [NeuTTS Studio](https://github.com/Nigh/neutts-studio)。

![K2 Studio 语音合成界面，最近合成中依次展示 K2-3481 的中文、日语和英语录音及播放、下载控件](docs/studio.png)

**K2-3481 三语试听**：[中文](https://cdn.jsdelivr.net/gh/Nigh/maid-k2-studio@main/docs/audio/zh.mp3) · [日语](https://cdn.jsdelivr.net/gh/Nigh/maid-k2-studio@main/docs/audio/ja.mp3) · [英语](https://cdn.jsdelivr.net/gh/Nigh/maid-k2-studio@main/docs/audio/en.mp3)

## Docker Compose 部署

准备 **Linux x86-64** 容器环境、Docker Compose v2、Git、Python 3.9+ 和 `curl`。准备模型和构建镜像时需要联网；镜像构建完成后可离线合成。宿主机不需要安装 Rust 或 ONNX Runtime。

```sh
git clone https://github.com/Nigh/maid-k2-studio.git
cd maid-k2-studio
python3 prepare.py
docker compose up -d --build --wait
docker compose exec studio cat /data/admin.token
```

打开 <http://127.0.0.1:8766>，用最后一条命令输出的管理员 Token 登录。选择朗读语言，输入文本，点击「合成语音」。浏览器支持时可边合成边听，也可以从「最近合成」下载 24 kHz 单声道 WAV。

- **模型准备**：`prepare.py` 下载并校验模型、词典、头像和原生依赖。下载中断后可重跑，校验通过的文件会复用。请保留 `compose.override.yaml`，它提供本地构建配置。
- **资源和限制**：默认容器上限为 1 个 CPU、512 MiB 内存。每次最多 300 个字符、30 秒音频；长文本请分段。
- **历史记录**：合成或回放后保留 24 小时。工作台与 API 共用 1 GiB 音频缓存，空间不足时优先清理最久未使用的音频。重要录音请及时下载。

## 接入 API

在「API Token」页为应用创建独立的 Token。完整值只显示一次，请保存到环境变量 `K2_TOKEN`。API Token 仅能读取音色和合成语音，不能查看工作台历史或管理凭据。

```sh
curl -fsS http://127.0.0.1:8766/api/voices \
  -H "Authorization: Bearer $K2_TOKEN"

curl -fsS http://127.0.0.1:8766/api/tts \
  -H "Authorization: Bearer $K2_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"voice":"maid-k2-3481","language":"zh","text":"早上好，今天阳光明媚。"}' \
  -o speech.wav
```

`text` 必填。`voice` 可省略，固定为 `maid-k2-3481`。`language` 可选 `zh`（默认）、`ja` 或 `en`。成功时返回 WAV 文件，API 合成不会出现在工作台历史中。

## 配置与维护

- **端口**：在项目根目录的 `.env` 中设置 `STUDIO_PORT=8766` 可更改宿主机端口。默认只监听 `127.0.0.1`。远程访问请用 HTTPS 反向代理转发到该端口，并传递 `X-Forwarded-Proto`。用 `curl -fsS http://127.0.0.1:8766/health` 检查服务。
- **登录**：浏览器会话有效期为 30 天。可在「API Token」页修改登录 Token（12–128 个可见 ASCII 字符，不含空格，不能以 `tts_` 开头）。修改后旧会话失效，已有 API Token 不变。
- **数据**：Docker 命名卷 `studio-data` 挂载到 `/data`，保存管理员 Token、会话、API Token 记录和语音缓存。迁移前请停服备份整个卷。`docker compose down` 保留数据，**加 `-v` 会删除数据卷**。
- **更新**：在项目目录执行 `git pull --ff-only`、`python3 prepare.py`，再执行 `docker compose up -d --build --wait`。启动失败时用 `docker compose logs --tail 100 studio` 查看日志。

## 模型与许可

- 中文和英语：[uezo/maid-k2-3481-tiny-voca](https://huggingface.co/uezo/maid-k2-3481-tiny-voca)，通过 ONNX Runtime 加载 INT8 模型。参见 [LICENSE](third-party/tiny-voca/LICENSE) 和 [NOTICE](third-party/tiny-voca/NOTICE)。
- 日语：[uezo/maid-k2-3481-chibi-tts](https://huggingface.co/uezo/maid-k2-3481-chibi-tts) 与 [Chibi Yomi](https://huggingface.co/simulacra-inc/chibi-yomi)，使用 [Chibi Runtime](https://github.com/simulacra-inc/chibi-runtime)。参见[运行时许可](third-party/chibi-runtime/LICENSE)和模型随附的 `LICENSE`、`NOTICE`。
