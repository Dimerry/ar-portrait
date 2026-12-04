# 18 内置 HTTPS 与证书配置

服务端有两种 TLS 形态，按部署条件二选一：

| 形态 | 适用 | 配置 |
|---|---|---|
| **反向代理终结 TLS**（默认） | NPM / Caddy / Traefik / 群晖反代 | 不用配任何 TLS 变量，保持明文 8090 给反代即可 |
| **进程内置 HTTPS** | 没有反代、想直接暴露、或设备只允许单端口 | 在 Web「系统 → 网络与 HTTPS」上传证书，或配 `AR_TLS_CERT` + `AR_TLS_KEY` |

两者可并存：反代在前面时留空即可，进程不会自己加密。

0.2.16+ 的默认形态是 **HTTP 8090 + HTTPS 8091 同时监听**（前提是证书/私钥文件都存在）。
上传证书后重启容器即可；8090 不会被关掉，也不会强制跳转。

## 一、启用内置 HTTPS

### 方式 A：Web 上传（推荐）

1. 打开「系统 → 网络与 HTTPS」
2. 选择 PEM 证书链（`fullchain.pem`）和私钥（`privkey.pem`）
3. 点「上传证书与私钥」
4. 重启容器

文件会写到 `<数据目录>/tls/cert.pem` 和 `<数据目录>/tls/key.pem`，私钥权限 `600`。
HTTP `8090` 和 HTTPS `8091` 随后同时监听。

### 方式 B：环境变量

```yaml
# docker-compose.yml
environment:
  AR_TLS_PORT: "8091"                    # HTTPS 端口，默认 8091
  AR_TLS_CERT: "/certs/fullchain.pem"   # 证书链（含中间证书）
  AR_TLS_KEY: "/certs/privkey.pem"      # 私钥
  AR_TLS_REDIRECT_PORT: "8080"          # 可选：额外监听 8080，308 跳到 HTTPS
volumes:
  - "./certs:/certs:ro"
```

```bash
docker compose up -d
docker logs ar-portrait | grep -i tls
# {"message":"ar-portrait listening (http)","http_addr":"0.0.0.0:8090"}
# {"message":"ar-portrait listening (https)","addr":"0.0.0.0:8091"}
```

要点：

- `AR_TLS_CERT` / `AR_TLS_KEY` 未设置时，默认读 `<数据目录>/tls/cert.pem` 与 `key.pem`；
  两个文件都存在才启用 HTTPS。
- 证书或私钥解析失败、证书与私钥不匹配，会在**下次启动**时直接退出，日志写明原因。
- 内置双监听**不发 HSTS**：HSTS 不区分端口，会把 `http://host:8090` 升级到不存在的 HTTPS 8090。
  需要 HSTS 的部署由反向代理统一添加。
- Cookie 的 `Secure` 按实际监听端口判断：8091 加，8090 不加；反代场景看 `AR_TRUST_PROXY` + `X-Forwarded-Proto`。
- `AR_TLS_PORT` 不能等于 `AR_PORT`；`AR_TLS_REDIRECT_PORT` 不能等于二者。
- `base_url()` 在内置 HTTPS 启用时默认用 `https://127.0.0.1:8091`；有 `AR_PUBLIC_URL` 时以它为准。
- 证书**不热重载**：续期后重启容器才会用新证书。
  这是刻意设计——证书异常应当尽快暴露，而不是静默地继续用旧的。

## 二、证书从哪来

### 自签（内网 / 测试）

```bash
mkdir -p certs && cd certs
openssl req -x509 -newkey rsa:2048 -nodes -days 3650 \
  -keyout privkey.pem -out fullchain.pem \
  -subj "/CN=ar.local" \
  -addext "subjectAltName=DNS:ar.local,IP:192.168.1.10"
```

浏览器首次访问会告警；把 `fullchain.pem` 导入系统/手机信任即可。适合纯局域网。

### Let's Encrypt（公网）

域名解析到本机、80 端口可达时，用 acme.sh 的 standalone 模式：

```bash
acme.sh --issue -d example.com --standalone
acme.sh --install-cert -d example.com \
  --key-file       /path/certs/privkey.pem \
  --fullchain-file /path/certs/fullchain.pem \
  --reloadcmd      "docker compose -f /path/app/docker-compose.yml restart ar-portrait"
```

`--reloadcmd` 里带上 restart，续期后才真正生效。

80 端口被反代占用时，改用 webroot 或 DNS-01，把证书写到同一个目录即可，应用侧配置不变。

### 复用反向代理已有的证书

反代（NPM）的证书一般在它的 data 目录下（如
`.../letsencrypt/live/npm-1/fullchain.pem`）。可以让服务端直接挂载该目录只读，
也可以让反代继续终结 TLS、应用侧保持明文——后者更省事，推荐。

## 三、权限与安全

- 私钥文件权限建议 `600`，属主为运行容器的用户或 root。
  容器内只需要**读**，挂载用 `:ro`。
- 私钥不要进 git。仓库 `.gitignore` 已忽略 `certs/`、`*.pem`、`*.key`。
- 启用内置 HTTPS 且 `AR_PUBLIC_URL` 仍是 `http://...` 时，分享链接会按
  `AR_PUBLIC_URL` 走 http——记得同步改 `AR_PUBLIC_URL=https://...`。
- 前面还有反代且终止了 TLS 时，把 `AR_TRUST_PROXY=true`，并让反代传
  `X-Forwarded-Proto: https`；Cookie 的 `Secure` 会按该头判断。

## 四、排查

| 现象 | 原因 | 处理 |
|---|---|---|
| 启动即退出，日志 `解析证书失败` | 文件是 DER 或内容不是 PEM | 用 `openssl x509 -in cert -noout -subject` 确认；`fullchain.pem` 需含中间证书 |
| `证书与私钥不匹配` | cert/key 配错文件 | `openssl x509 -noout -modulus -in cert.pem` 与 `openssl rsa -noout -modulus -in key.pem` 的哈希应一致 |
| HTTPS 200 但登录 500，提示 `Missing request extension: ConnectInfo` | 旧版本自定义监听丢了客户端地址 | 已修（`src/tls.rs` 每连接注入 `ConnectInfo`）；升级到 0.2.4+ |
| 浏览器一直跳 http | 只配了 `AR_TLS_REDIRECT_PORT`，前面的反代仍按 http 转发 | 反代的上游协议改成 https，或去掉跳转配置 |
| 续期后仍是旧证书 | 未重启进程 | 在 `acme.sh --install-cert` 的 `--reloadcmd` 里加 restart |