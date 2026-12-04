# 部署中继和邀请解析服务

线上邀请解析、中继和共享 MCP 使用同一个通信服务，见[统一通信服务](../services/grok/README.md)。
下文 Compose 说明独立组件的运行方式。

在仓库根目录执行一条 Compose 命令，即可启动中继、邀请解析和 HTTPS 反向代理。三项服务共用一个域名，例如 `relay.maxgent.cc`。

客户端默认使用 `https://relay.maxgent.cc`，不查询公共中继列表，也不使用 n0 DNS/pkarr 地址发现。显式团队中继覆盖默认地址。

邀请凭据先在客户端加密，再上传到邀请解析服务。服务器保存密文，解密密钥保留在邀请链接的 `#` 片段中。

## 范围与前提

- 在服务器上检出包含本次变更的仓库代码。
- 安装 Docker 和 Docker Compose V2。
- 将实际域名的公共 DNS `A` 或 `AAAA` 记录指向服务器。若两种记录都存在，两种地址均需正确。
- 允许外部访问服务器的 TCP `80` 和 `443` 端口。
- 若旧中继或反向代理占用这两个端口，先保存配置，再停止占用端口的服务。
- 使用支持短邀请链接的新版 Reason Network 客户端。

根目录 `compose.yaml` 定义以下服务。默认 Compose 项目名称为 `reason-relay`。

| 服务 | 实现 | 端口与职责 |
| --- | --- | --- |
| `proxy` | [Caddy 官方镜像](https://hub.docker.com/_/caddy) `caddy:2.11.7-alpine` | 对外提供 TCP `80` 和 `443`，处理证书与请求路由。 |
| `relay` | [iroh 官方中继镜像](https://hub.docker.com/r/n0computer/iroh-relay) `n0computer/iroh-relay:v1.4.1` | 在容器网络内的 HTTP `8080` 提供中继连接。 |
| `invites` | 从 `services/invites/Dockerfile` 构建 | 在容器网络内的 HTTP `8080` 保存和解析邀请密文。 |

`relay` 和 `invites` 不直接映射宿主机端口。Caddy 为公共域名自动申请并续签 HTTPS 证书。公共 DNS、端口和持久存储的要求见 [Caddy 自动 HTTPS 文档](https://caddyserver.com/docs/automatic-https)。

默认中继配置使用纯 HTTP，不配置内部 TLS，也不启用指标服务。它未启用 QUIC 地址探测（QUIC Address Discovery，QAD）。公网网络地址转换（NAT）发现少一种方法，中继转发和局域网直连仍可用。

如果原有中继启用了 QAD 或访问白名单，先评估并迁移这些配置。根目录 Compose 的默认配置不包含原部署的这些设置。

## 启动与检查

在仓库根目录执行以下命令。将示例域名替换为实际域名：

```sh
RELAY_DOMAIN=relay.maxgent.cc docker compose up -d --build
```

`RELAY_DOMAIN` 为必填项。以下运维命令使用相同的环境变量前缀。也可以在部署环境中持久设置该变量。

```sh
RELAY_DOMAIN=relay.maxgent.cc docker compose ps
RELAY_DOMAIN=relay.maxgent.cc docker compose logs --tail=100 proxy relay invites
curl --fail https://relay.maxgent.cc/healthz
```

预期三项服务均已启动，HTTPS 健康检查返回成功。对外的 `/healthz` 来自 `relay`，不是邀请容器的健康接口。

首次签发证书需要等待。容器健康状态仅确认进程和内部接口可用；公网 HTTPS 就绪后，再检查邀请和中继连接。

Caddy 将 `/invites`、`/invites/*` 和 `/join/*` 转发给 `invites`。其余 HTTPS 请求转发给 `relay`，包括中继 WebSocket。HTTP `/generate_204` 保留中继的 `204` 探测响应，其余 HTTP 请求以 `308` 跳转到 HTTPS。

## 验证邀请加入

先检查邀请请求是否进入独立服务：

```sh
curl --silent --show-error --output /dev/null --write-out '%{http_code}\n' https://relay.maxgent.cc/invites/AAAAAAAAAAAAAAAAAAAAAA
```

预期返回 `404`，对应不存在的邀请标识。随后验证实际加入流程：

1. 在该团队的新版客户端运行 `reason-network link`。
2. 检查输出是否为 `https://relay.maxgent.cc/join/<id>#<key>`。
3. 在浏览器中打开完整链接。预期显示中文加入说明。
4. 将完整链接粘贴给另一台电脑上的编码 agent，或传给新版 `reason-network join`。
5. 检查新电脑是否成功加入原团队。

`id` 和 `key` 各有 22 个字符。客户端根据 `id` 下载密文，再用 `key` 解密出原有 `rn1-…` 凭据。浏览器和客户端不会在 HTTP 请求中发送 `#` 后的密钥。

首次查询短链接需要访问邀请服务。短链接默认保存 30 天。刷新窗口为有效期的最后 10%，最多提前一小时。在刷新窗口内重新运行 `reason-network link` 会尝试生成新链接；刷新失败时保留仍有效的缓存。原短链接到期后无法查询。

完整的 `rn1-…` 凭据继续遵循团队原有的有效期与撤销规则。团队替换邀请链接或移除成员后，旧密文不会使失效凭据重新有效。邀请服务不可用或尚未部署时，客户端继续提供完整邀请链接。

## 持久数据与更新

Compose 使用以下命名卷：

| 卷 | 内容 |
| --- | --- |
| `invites-data` | 邀请数据库，容器内路径为 `/data/invites.sqlite3`。 |
| `caddy-data` | HTTPS 证书、私钥及 Caddy 的其他持久数据。 |
| `caddy-config` | Caddy 保存的配置状态。 |

邀请容器以 UID/GID `10001:10001` 运行。普通容器重启和重建会保留这些卷。可执行以下命令检查重启后的短链接：

```sh
RELAY_DOMAIN=relay.maxgent.cc docker compose restart invites
```

预期尚未到期的邀请仍能解析。更新代码后，重新执行启动命令即可重建并替换服务。

`docker compose down` 保留命名卷。`docker compose down -v` 会删除卷及其中的数据，不能用于普通升级。

如果已有独立邀请服务，先停止旧服务，再迁移数据库到新的 `invites-data` 卷。也可以将根 Compose 中的该卷声明为 `external`，并指定已核实的旧卷名。本仓库未记录现有生产卷名或宿主机路径。

## main 自动发布

[发布工作流](../.github/workflows/publish-invites.yml) 在本仓库 `main` 收到 push 时自动测试、构建并发布邀请、中继和共享 MCP 的统一服务镜像。PR、fork 和其他分支不获得发布身份。客户端版本标签不触发服务器发布。

发布任务进入受保护的 GitHub Environment `invites`。该 Environment 的 deployment branch policy 必须只允许 `main`。AWS OIDC 信任需匹配该仓库实际的不可变身份和 `invites` Environment；不能使用仓库通配信任。

维护者在该 Environment 配置以下输入。私有部署坐标使用 secrets，避免以后公开仓库时出现在源码或日志中。

| 类型 | 名称 | 用途 |
| --- | --- | --- |
| Variable | `AWS_REGION` | 私有镜像仓库所在区域。 |
| Secret | `AWS_ROLE_ARN` | 仅可发布此服务镜像的 OIDC role。 |
| Secret | `ECR_REPOSITORY_URI` | 专用私有 ECR 仓库地址，不含 tag 或 digest。 |
| Secret | `DELIVERY_REPOSITORY` | 私有交付仓库的 `owner/repository`。 |
| Secret | `DELIVERY_WORKFLOW` | 私有交付 workflow 文件名或 ID。 |
| Secret | `DELIVERY_APP_ID` | 交付 GitHub App 的 ID。 |
| Secret | `DELIVERY_APP_PRIVATE_KEY` | 该 App 的私钥。 |

交付 App 仅安装到目标私有仓库，并且只授予 `Actions: write`。发布任务取得的 installation token 也只请求该权限，用于 dispatch。GitHub 不能把该权限进一步限制到单个 workflow；App 安装范围和私有接收端校验仍需保持最小。不要授予公开发布任务 GitOps 源码读取或配置写入权限。

每次发布使用唯一的 `source-<SHA>-<run>-<attempt>` tag，并记录 image digest。线上组合镜像使用现有 Tooling 节点的 `linux/amd64` 架构。发布产物 `reason-service-image-<run>-<attempt>/image.json` 只保存源码 SHA、镜像 tag、digest、run ID 和 attempt，不包含云账号、镜像地址、凭据或私有配置。

发布前，工作流对构建出的同一个镜像执行组合服务验收。验收通过后才推送该镜像并记录注册表 digest。

镜像发布成功后，独立 dispatch 任务将这五个标识发给私有接收端。接收端必须核对真实发布 run、`publish` job 成功和同一份产物，再提交统一 `reason-relay` 服务的镜像更新 PR。旧邀请镜像与组合镜像使用不同的产物名，接收端拒绝交叉部署。配置合并后，已有 Argo CD Application 自动同步。公开任务不检出或归档私有配置仓。

现有镜像仓库与发布身份继续使用。组合服务迁移顺序为：发布组合镜像 → 核实真实产物与 digest → 合入新接收端及组合部署配置 → Argo CD 读取新版本 → 移除旧邀请 Deployment 并等待卷交接 → 验证统一服务。旧接收端拒绝新的产物名，不会把组合镜像部署到旧邀请服务。迁移前备份邀请 SQLite，保留已有数据卷。证书与代理路由继续由私有部署配置管理。

若需重试发布，重新运行整个 workflow。不能只重跑 dispatch 后复用前一 attempt 的发布标识。工作流成功只证明镜像发布和交付请求成功；上线后仍需验证真实加入和数据库持久性。

本地使用独立的部署配置和临时目录保存凭据。不要把 `.env`、AWS 凭据、kubeconfig、证书私钥或 Terraform state 放进仓库或上传为 artifact。公开验证公钥、证书指纹和域名不是凭据。

## 代码与本地验证

| 文件 | 职责 |
| --- | --- |
| `compose.yaml` | 统一运行三项服务并保留数据。 |
| `services/relay/Caddyfile` | HTTPS、邀请路由和中继反向代理。 |
| `services/relay/relay.toml` | iroh 中继的 HTTP 监听配置。 |
| `src/network/join_link.rs` | 加密、发布和解析短邀请链接。 |
| `src/daemon/teamops.rs` | 将短邀请接入原有团队加入流程。 |
| `services/invites/server.py` | 保存和读取邀请密文。 |
| `services/invites/Dockerfile` | 为独立 Compose 运行构建邀请组件。 |
| `services/grok/Dockerfile` | 构建线上统一通信服务镜像。 |

在有 Docker 的开发机上运行以下烟雾测试：

```sh
python3 -B services/relay/test_compose.py
```

测试使用 `localhost`、内部证书颁发机构（CA）、临时端口和临时卷。它验证本地三容器路径，不修改生产部署，也不验证公共 DNS 或生产证书签发。

邀请服务另有真实 HTTP 与临时 SQLite 测试：

```sh
python3 -B services/invites/test_server.py
```

## 邀请接口与限制

| 请求 | 返回 |
| --- | --- |
| `POST /invites`，JSON `{"payload":"<base64url密文>"}` | HTTP `200`，JSON `{"id":"<id>","expires_at":<Unix秒>}`。重复提交同一密文会刷新保存期限。 |
| `GET /invites/<id>` | HTTP `200`，JSON `{"payload":"<base64url密文>","expires_at":<Unix秒>}`。不存在或已到期时返回 `404`。 |
| `GET /join/<id>` | 中文加入说明页。页面从本地 URL 片段读取密钥。不存在或已到期时返回 `404`。 |
| 邀请容器内部 `GET /healthz` | HTTP `200`，JSON `{"ok":true}`。供容器健康检查使用。 |

`payload` 由版本字节 `1`、12 字节随机数及 AES-128-GCM 密文和认证标签组成。它使用无填充 Base64URL 编码，解码后的长度为 30 至 4096 字节。`id` 是完整 `payload` 的 SHA-256 摘要前 16 字节，采用相同编码。已有标识下的密文不能被替换。

服务拒绝超过 8192 字节的请求体。发布请求必须包含单个 `Content-Length`，且内容类型为 `application/json`。服务拒绝跨源发布，不提供跨源资源共享（CORS）。默认最多处理 16 个并发连接，每次读取的超时为 5 秒。

以下环境变量可在 `invites` 的 Compose `environment` 中配置：

| 环境变量 | 默认值 | 含义 |
| --- | --- | --- |
| `INVITES_DB` | `/data/invites.sqlite3` | SQLite 数据库路径。 |
| `INVITES_BIND` | `0.0.0.0` | 容器内监听地址。 |
| `INVITES_PORT` | `8080` | 容器内监听端口。更改后需同步代理目标和健康检查。 |
| `INVITES_TTL_SECONDS` | `2592000` | 保存期限，单位为秒。范围为 `1` 至 `2592000`。 |
| `INVITES_MAX_RECORDS` | `10000` | 有效记录容量。容量已满时，新发布返回 `503`。 |
| `INVITES_PUBLISH_PER_MINUTE` | `60` | 全服务发布令牌桶的容量及每分钟补充量。超限返回 `429`。 |

发布请求会清理已到期记录。服务不会为新邀请而删除未到期记录。服务不记录请求路径和请求体。
