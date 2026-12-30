# Preen AI 供应商额度池、429 冷却避让与确定性角色路由

零硬编码预设，通过结构化命令配置供应商订阅池、模型权重与语义路由角色（如 `fast`、`design`、`code`、`review`）。

## 1. 供应商与关联模型管理（`preen provider`）

```sh
preen provider list --json
preen provider add <provider-id> --name "<Name>" --window <rolling|monthly|payg> --hours 5 --agents codex,omp,opencode [--probe-cmd "<cmd>"] --json
preen provider add-model <model-id> --provider <provider-id> --roles fast,code --priority 90 --agents codex --json
preen provider remove-model <model-id> --json
preen provider remove <provider-id> --json
```

## 2. 实时额度上报与 429 冷却避让（`preen quota`）

```sh
# 查询所有供应商余量、重置倒计时与冷却解锁时间
preen quota status --json

# 单条上报或通过 stdin 批量导入 JSON 额度快照
preen quota report <provider-id> --remaining 75% --resets-in 4h --json
echo '{"openai-pro":{"remaining_pct":80,"level":"healthy"}}' | preen quota import --stdin --json

# 遇到 429 限流或配额耗尽时标记单模型或整供应商冷却（自动触发角色路由降级切换）
preen quota cooldown --model <model-id> --for 30m --reason "429 rate limit" --json
preen quota cooldown --provider <provider-id> --for 1h --reason "quota exhausted" --json
preen quota clear <model-or-provider-id> --json

# 触发配置了本地 probe_command 的供应商探针刷新（任一探针失败返回非零退出码）
preen quota refresh [<provider-id>] --json
```

## 3. 语义角色梯队与实时最优候选裁决（`preen route`）

选路引擎统一按有效综合得分（模型 `priority` + 供应商余量加权 + 临近重置窗口高余量消耗加成 `+12`）裁决，自动剔除未安装客户端与处于冷却/耗尽状态的候选：

```sh
preen route list --json
preen route set-role <role-id> --description "<职责说明>" --intents keyword1,keyword2 --json
preen route remove-role <role-id> --json
preen route add-candidate <role-id> --agent codex [--model <model-id>] [--provider <provider-id>] --json
preen route remove-candidate <role-id> --index <1-based> --json
preen route pick --role <role-id> --json
preen route set-agent-args --agent kimi-cli --args-json '["--auto"]' --json
preen route get-agent-args --agent kimi-cli --json
preen route sync-skill --json
```

`ResolvedRoute.cooled` 仅在 `true` 时序列化，`false` 时省略。`true` 表示最后兜底只能选中仍在冷却的目标，宿主不得重试自旋；普通降级候选仍省略该字段。阶段使用 `pinned_agent` / `pinned_model` 时，冷却同时检查固定模型及其在 `models` 中登记的自有供应商，并在路由结果的 `provider` 中返回该供应商。

### 按 Agent 的全局启动参数（`launch_args`）

- 存储于 `preen.toml` 的 `[routing.agent_args]`（键为 `ManagedAgentId` kebab-case 名，如 `kimi-cli = ["--auto"]`），对指定 Agent 跨所有角色、动态模型池、降级/兜底与 `pinned_agent` 固定阶段统一生效，与角色候选解耦，无需先添加候选。
- `set-agent-args --args-json '<json>'` 要求合法 JSON 字符串数组（`Vec<String>`），参数中的空格按原样保留；传 `'[]'` 删除该 Agent 的配置；包含 NUL（`\u0000`）、非数组或非字符串元素时返回错误且不写入配置。
- `get-agent-args --agent <id> --json` 严格只读，返回 `{"agent":"kimi-cli","launch_args":[...]}`（未配置时为 `[]`）；`set-agent-args --json` 同样返回 `launch_args` 及 `status`（`updated` / `cleared`）。
- `route pick --json` 与工作流派发的 `resolved_route` 始终包含 `launch_args` 字段，取自最终选中的 `agent`（降级或固定阶段亦如此）。
- 宿主按 argv 边界派发：以 `resolved_route.binary_path`（为空时按 `resolved_route.agent` 解析本机二进制）启动进程，把 `launch_args` 逐项作为独立 argv 元素传入（不拼成 shell 命令字符串、不二次拆分或做 shell 求值），再按 `resolved_route.model` 追加对应模型选项。保留宿主自身权限边界，Preen 不内置 `--auto` 等具体权限参数，也不代为启动 Agent。
