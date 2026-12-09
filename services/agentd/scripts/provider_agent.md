# Native provider agent

An ACP v1 stdio child for agentd's existing `driver: "acp"`. Runs entirely in
Mix. Use `mix /path/to/services/agentd/scripts/provider_agent.mix --provider
anthropic|openai|gemini`. For review instances append `--tools none`; the
`read-only` and `plan` session modes also disable all tools. The default mode
asks before every write, edit or terminal command, even on instances whose
agentd policy supplies the answer automatically. It offers no permanent grant.

Set these through the instance's `env` / protected `env_file`, never argv:

| Environment | Meaning |
|---|---|
| `PROVIDER_BASE_URL` | Origin, without trailing slash or API path; e.g. `https://api.example.com` |
| `PROVIDER_MODEL` | Required initial model ID; change with ACP `model` |
| `PROVIDER_API_KEY` | Header credential; optional for local OpenAI servers |
| `PROVIDER_USAGE_HOOK` | Optional JSON argv array; usage JSON on stdin, output discarded |
| `PROVIDER_BUDGET_HOOK` | Optional JSON argv array; `{provider,model}` on stdin; nonzero or failure refuses HTTP |
| `PROVIDER_MAX_CALLS` | Model calls per prompt, default 8, maximum 64 |
| `PROVIDER_MAX_TOKENS` | Input plus output tokens per prompt, default 32768 |
| `PROVIDER_TOOL_OUTPUT_BYTES` | UTF-8 byte cap per tool reply, default 16384, maximum 1048576, including truncation marker |
| `PROVIDER_WALL_SECONDS` | Turn deadline, default 120, maximum 600 |

For example, an instance can use `driver: "acp"`,
`argv: ["mix", "/home/user/Projects/mixviu/services/agentd/scripts/provider_agent.mix",
"--provider", "openai", "--tools", "none"]`, with `env` containing
`PROVIDER_BASE_URL: "http://127.0.0.1:8080"` and `PROVIDER_MODEL: "local-model"`.
Use `anthropic` for GLM/z.ai or DeepSeek Messages endpoints, `openai` for
DeepSeek Chat Completions or compatible local servers, and `gemini` for
Google generateContent. Supply the origin matching the provider's published
endpoint; prefixes such as `/api/anthropic` can be included in the base URL.

OpenAI effort maps to `reasoning_effort`; Gemini maps low/medium/high to
1024/4096/8192 thinking tokens. Messages-compatible APIs have no common effort
contract, so that shape clearly refuses anything except `none`. Endpoints or
models without these reasoning features may reject them; errors end the turn.

The provider returns ordinary JSON, then emits text as ACP message chunks.
There is no SSE stream to reassemble. HTTP has a native 64 MiB receive cap;
JSON over 4 MiB is refused before parsing. At most 32 tool calls are accepted
from one response. Redirects are disabled. A call times out after 30 seconds;
terminal execution after 10 seconds. Rate-limited sends, empty-body 5xx refusals
and confirmed connection refusals have at most two retries. Retry-After seconds
or HTTP dates are capped at two seconds. Quota failures and ambiguous transport
failures are never retried. There is no context pruning: token usage is checked
after each response, so a provider can exceed the input budget on its final call.

Tools use ACP client methods exclusively: reads/writes through `fs/*`, exact
unique-match edits through read then write, command argv through
`terminal/create`, `wait_for_exit`, `output`, `release`. `glob` runs the bundled
Mix glob helper through an ACP terminal and asks execution permission. agentd
does not provide an ACP directory-list method. Its existing terminal confinement
limits still apply; this is not an OS sandbox. Tool output is scrubbed before
truncation, then returned with the original tool-call identity. Gemini's original
model parts (including thought signatures) are preserved for the next request.

Usage updates carry `_meta.providerUsage` with provider, actual model, token
counts, duration and status; the turn result carries the accumulated records in
`_meta.usage`. Non-standard stop details are in `_meta.providerStopReason` and
a visible message, with a valid ACP stopReason. Budget refusals produce a usage
update but no usage hook (there was no model call). A cancelled/incomplete send
records `interrupted_usage_unknown`, with zero *known* tokens; the hook must not
treat that as proof of zero spend. Hooks have a five-second timeout and failures
stop the turn. The repository ships no ledger or cap hook. Configure Gemini's
hub ledger and spend cap here before enabling a real Gemini instance.

The stdio reader forwards ingress to a short-lived native Bus citizen, matching
agentd's ACP ingress pattern. HTTP runs in an owned Mix child so cancellation
stays responsive. Credentials remain in environment/header values. Outgoing
frames are scrubbed; hooks refuse records containing the credential; child
diagnostics and hook output are discarded.

Phase 1 (text/configuration/accounting) and phase 2 (bounded tools) are delivered.
Phase 3 MCP discovery and Bus tool calls are deferred: `mcpServers` currently
supplies no model tools. There is no resume or durable conversation storage.
The existing `tools/mix_services_test.mix` agentd glob selects all five
`provider_*_test.mix` scripts automatically. Tests use owned loopback `http_recv`
POST fixtures and a private noded broker; `http_serve` only supports GET/HEAD.
