# 打印字体许可清单

完整 OFL 1.1 文本见同目录 [`OFL-1.1.txt`](./OFL-1.1.txt)。

- **ButTaiwan GenYo / GenRyu / GenWan / Genseki / GenSen**：SIL OFL 1.1，可商用、再分发、子集化；保留 OFL 与版权声明。上游：<https://github.com/ButTaiwan>。
- **Nowar Rounded**：SIL OFL 1.1，保留字体名 Nowar / 有爱 / 有愛；子集版必须改名后分发。
  - 当前 `nowar.otf` 的内部族名是 `Nowar Rounded Subset`，仍是子集版且含保留字名。按 OFL 的 Reserved Font Name 条款，再分发前应换成未修改版本，或用字体工具把内部名称改成不含 `Nowar` 的新名字。
- **Source Han Serif / Noto Serif CJK**：SIL OFL 1.1，可商用、再分发、子集化。
  - 当前 `source-han-serif` 实际分发的是 `NotoSerifCJK-Regular.ttc`（Debian `fonts-noto-cjk` 中的同一个文件），完整许可与版权声明见镜像内 `/app/fonts/NotoSerifCJK-LICENSE.txt`。
- **GNU Unifont**：GPLv2+ 字体嵌入例外，并提供 OFL 1.1 双许可；本项目按 OFL 分发时保留许可证与版权声明。
- **峄山碑篆体**（`eshanbei.ttf`）：
  - 作者：字传，版本 1.00（2022/09/08）。
  - 来源与授权说明：<https://www.maoken.com/freefonts/21952.html>
  - 作者声明：个人和企业均可免费商用；允许嵌入系统、软件、APP 等。
  - **不允许修改字体或制作衍生版本**；不允许将字库本身单独出售。
  - 本项目未修改该字体。内部 ID / 文件名 `eshanbei` 为兼容已有 API 与数据库设置而保留，不是字体的正式名称。
- “个人免费、商用需授权”的字体一律不打包。
