#!/bin/sh
# 容器入口：按需拉起内置 CUPS，然后运行服务本体。
#
# 三种打印形态：
#   1. 不配任何东西（默认）：容器内起 cupsd，队列由应用按打印机记录自动创建
#      —— 要求容器以 root 运行（cupsd 需要写 /etc/cups、/var/spool/cups）
#   2. CUPS_SERVER=host:631：用宿主/另一台机器上的 CUPS，容器内不起 cupsd
#   3. AR_LOCAL_CUPS=0：同上，显式禁用内置 CUPS
set -e

if [ "${AR_PRINT_BACKEND:-cups}" = "cups" ] \
   && [ -z "${CUPS_SERVER:-}" ] \
   && [ "${AR_LOCAL_CUPS:-1}" != "0" ]; then
  if [ "$(id -u)" = "0" ]; then
    mkdir -p /run/cups /var/spool/cups /var/log/cups
    # cupsd 会自己 daemonize；重复启动只会报「已在运行」，忽略即可
    cupsd >/dev/null 2>&1 || true
    # 等 socket 出现再继续，避免应用抢先建队列失败
    i=0
    while [ ! -S /run/cups/cups.sock ] && [ "$i" -lt 50 ]; do
      i=$((i + 1))
      sleep 0.1
    done
    if [ -S /run/cups/cups.sock ]; then
      echo "[entrypoint] 内置 CUPS 已就绪"
    else
      echo "[entrypoint] 警告：CUPS 未能启动，打印会失败（可设 AR_LOCAL_CUPS=0 只用外部 CUPS）" >&2
    fi
  else
    echo "[entrypoint] 非 root 运行：跳过内置 CUPS，请设置 CUPS_SERVER 指向外部 CUPS" >&2
  fi
fi

exec "$@"