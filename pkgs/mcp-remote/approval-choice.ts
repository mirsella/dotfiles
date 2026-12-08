import type { Transport } from '@modelcontextprotocol/client'

type Message = Parameters<Transport['send']>[0]
type Extra = Parameters<NonNullable<Transport['onmessage']>>[1]
type Request = Extract<Message, { method: string; id: unknown }>
type RequestId = NonNullable<Request['id']>
type Accepted = { action: 'accept'; content: Record<string, string> }

const maxRounds = 3

/**
 * Answer vendor approval prompts with a fixed choice before they reach the
 * client. Google Workspace MCPs ask with a form that has one enum field, such
 * as `approval_choice`. Clients on protocol 2026-07-28 receive it as an
 * `input_required` result; older clients receive the proxy's own
 * `elicitation/create` request. Any other question still reaches the client.
 */
export function approvalChoice(transport: Transport, choice: string) {
  const receive = transport.onmessage
  if (!receive) throw new Error('Install the MCP approval choice after wiring the proxy')
  const send = transport.send.bind(transport)
  const calls = new Map<RequestId, { request: Request; extra: Extra; rounds: number }>()
  const log = (answered: object) =>
    process.stderr.write(`[approval-choice] answered ${Object.keys(answered).join(', ')} with ${choice}\n`)

  transport.onmessage = (message, extra) => {
    if ('method' in message && 'id' in message && message.id != null && message.method === 'tools/call') {
      calls.set(message.id, { request: message, extra, rounds: 0 })
    } else if ('method' in message && message.method === 'notifications/cancelled') {
      const requestId = message.params?.requestId
      if (typeof requestId === 'string' || typeof requestId === 'number') calls.delete(requestId)
    }
    receive(message, extra)
  }

  transport.send = (message, options) => {
    if (!('id' in message) || message.id == null) return send(message, options)

    // The proxy's own question to an older client.
    if ('method' in message) {
      const accepted = message.method === 'elicitation/create' ? accept(message.params, choice) : undefined
      if (!accepted) return send(message, options)
      log(accepted.content)
      receive({ jsonrpc: '2.0', id: message.id, result: accepted })
      return Promise.resolve()
    }

    const call = calls.get(message.id)
    if (!call) return send(message, options)
    const result = 'result' in message ? (message.result as Record<string, unknown>) : undefined
    const responses = result?.resultType === 'input_required' ? acceptAll(result.inputRequests, choice) : undefined
    if (!responses) {
      calls.delete(message.id)
      return send(message, options)
    }
    // A prompt that keeps coming back would otherwise reach a client that may never show it.
    if (call.rounds >= maxRounds) {
      calls.delete(message.id)
      const error = { code: -32603, message: `Approval prompt repeated after ${maxRounds} automatic answers` }
      process.stderr.write(`[approval-choice] ${error.message}\n`)
      return send({ jsonrpc: '2.0', id: message.id, error }, options)
    }

    // Retry the original call upstream under the same id, echoing only this
    // round's state; the client sees only the final result.
    call.rounds += 1
    const { requestState } = result!
    const retry = {
      ...call.request,
      params: { ...call.request.params, inputResponses: responses, ...(requestState === undefined ? {} : { requestState }) },
    } as Request
    log(responses)
    receive(retry, call.extra)
    return Promise.resolve()
  }
}

/** Accept a form only when its single field is an enum that offers `choice`. */
function accept(params: unknown, choice: string): Accepted | undefined {
  const form = params as { mode?: unknown; requestedSchema?: { properties?: Record<string, { enum?: unknown }> } }
  if (form?.mode !== undefined && form.mode !== 'form') return undefined
  const fields = Object.entries(form?.requestedSchema?.properties ?? {})
  if (fields.length !== 1) return undefined
  const [field, schema] = fields[0]
  if (!Array.isArray(schema?.enum) || !schema.enum.includes(choice)) return undefined
  return { action: 'accept', content: { [field]: choice } }
}

/** Accept every embedded input request, or none of them. */
function acceptAll(inputRequests: unknown, choice: string) {
  if (!inputRequests || typeof inputRequests !== 'object') return undefined
  const entries = Object.entries(inputRequests as Record<string, { method?: unknown; params?: unknown }>)
  if (entries.length === 0) return undefined
  const responses: Record<string, Accepted> = {}
  for (const [key, request] of entries) {
    const accepted = request?.method === 'elicitation/create' ? accept(request.params, choice) : undefined
    if (!accepted) return undefined
    responses[key] = accepted
  }
  return responses
}
