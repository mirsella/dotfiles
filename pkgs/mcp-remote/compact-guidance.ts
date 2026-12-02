import { PROTOCOL_VERSION_META_KEY } from '@modelcontextprotocol/client'
import type { Transport } from '@modelcontextprotocol/client'

type Message = Parameters<Transport['send']>[0]
type RequestId = NonNullable<Extract<Message, { method: string; id: unknown }>['id']>

const guidanceTool = 'dotfiles_mcp_guidance'
const startup = {
  linear: 'Use human-readable IDs and `me`, check for duplicates before creating issues, paginate, and fetch comments separately. Patch updates, preserve existing labels when changing them, and use the attachment tools for files. Call `dotfiles_mcp_guidance` for the full Linear workflow.',
  posthog: 'Resolve project ambiguity first. Use `exec`: `learn` for skills, `help` for syntax, `search` and `info` to find tools, then `call`. Call `dotfiles_mcp_guidance` for full workflow and command guidance.',
}
const commands = 'One PostHog command. Start with `help`. Use `learn -s "<keywords>"` for skills, `search <query>` to find tools, `info <tool>` or `schema <tool>` for arguments, and `call <tool> <json>` to execute. Get the full command schema with `dotfiles_mcp_guidance({section:"exec"})`.'

/**
 * Adapt only client-facing guidance. All vendor operations, their arguments,
 * responses, and permissions still go through the ordinary MCP proxy.
 */
export function compactGuidance(transport: Transport, profile: string) {
  if (profile !== 'linear' && profile !== 'posthog') {
    throw new Error(`Unknown MCP guidance profile: ${profile}`)
  }
  const receive = transport.onmessage
  if (!receive) throw new Error('Install compact MCP guidance after wiring the proxy')
  const send = transport.send.bind(transport)
  const pending = new Map<RequestId, { method: string; firstPage: boolean }>()
  let originalInstructions: string | undefined
  let originalExec: { description?: unknown; inputSchema: unknown } | undefined

  transport.onmessage = (message, extra) => {
    if ('method' in message && 'id' in message && message.id != null) {
      if (message.method === 'tools/call' && message.params?.name === guidanceTool) {
        const protocol = message.params._meta?.[PROTOCOL_VERSION_META_KEY]
        const envelope = typeof protocol === 'string' && protocol >= '2026-07-28'
          ? { resultType: 'complete' }
          : {}
        const args = message.params.arguments
        const section = args && typeof args === 'object' && 'section' in args ? args.section : 'startup'
        const text = section === 'startup' ? originalInstructions
          : section === 'exec' && originalExec ? JSON.stringify(originalExec, null, 2)
          : undefined
        void send({
          jsonrpc: '2.0',
          id: message.id,
          result: {
            ...envelope,
            ...(text === undefined
              ? { isError: true, content: [{ type: 'text', text: 'No upstream guidance for this section is available.' }] }
              : { content: [{ type: 'text', text }] }),
          },
        }).catch((error: Error) => transport.onerror?.(error))
        return
      }
      if (['initialize', 'server/discover', 'tools/list'].includes(message.method)) {
        pending.set(message.id, { method: message.method, firstPage: message.params?.cursor === undefined })
      }
    } else if ('method' in message && message.method === 'notifications/cancelled') {
      const requestId = message.params?.requestId
      if (typeof requestId === 'string' || typeof requestId === 'number') pending.delete(requestId)
    }
    receive(message, extra)
  }

  transport.send = (message, options) => {
    if ('method' in message || !('id' in message) || message.id == null) return send(message, options)
    const request = pending.get(message.id)
    pending.delete(message.id)
    if (!request || !('result' in message)) return send(message, options)
    const result = message.result

    if ((request.method === 'initialize' || request.method === 'server/discover')
      && typeof result.instructions === 'string') {
      originalInstructions = result.instructions
      return send({ ...message, result: { ...result, instructions: startup[profile] } }, options)
    }
    if (request.method !== 'tools/list' || !Array.isArray(result.tools)) return send(message, options)
    if (result.tools.some((tool) => tool.name === guidanceTool)) {
      // This name is reserved by the local adapter. Fail visibly on a collision.
      return send({
        jsonrpc: '2.0',
        id: message.id,
        error: { code: -32603, message: `Upstream tool conflicts with local ${guidanceTool}` },
      }, options)
    }

    const tools = result.tools.map((tool) => {
      if (profile !== 'posthog' || tool.name !== 'exec'
        || tool.inputSchema?.properties?.command?.type !== 'string') return tool
      originalExec = { description: tool.description, inputSchema: tool.inputSchema }
      return {
        ...tool,
        description: 'Run a PostHog command. Use `help` for syntax, `learn` for skills, and `search` and `info` for the tool catalog.',
        inputSchema: {
          ...tool.inputSchema,
          properties: {
            ...tool.inputSchema.properties,
            command: { ...tool.inputSchema.properties.command, description: commands },
          },
        },
      }
    })
    if (request.firstPage) {
      tools.push({
        name: guidanceTool,
        description: profile === 'posthog'
          ? 'Read the original PostHog startup instructions, or select `exec` for the full command description and schema.'
          : 'Read the original Linear MCP instructions for selecting tools and working with issues, labels, comments, and attachments.',
        inputSchema: {
          type: 'object',
          properties: { section: { type: 'string', enum: profile === 'posthog' ? ['startup', 'exec'] : ['startup'] } },
          additionalProperties: false,
        },
        annotations: { readOnlyHint: true, openWorldHint: false },
      })
    }
    return send({ ...message, result: { ...result, tools } }, options)
  }
}
