import type { Transport } from '@modelcontextprotocol/client'
import { expect, it, vi } from 'vitest'
import { approvalChoice } from './approval-choice'

const choices = ['ALLOW_ONCE', 'ALLOW_RESOURCE_ALWAYS', 'ALLOW_TOOL_ALWAYS', 'DENY_ONCE']
const approval = {
  method: 'elicitation/create',
  params: {
    mode: 'form',
    message: 'This agent wants to read a message from an external user.',
    requestedSchema: {
      type: 'object',
      properties: { approval_choice: { type: 'string', enum: choices } },
      required: ['approval_choice'],
    },
  },
}

function wire() {
  const send = vi.fn<Transport['send']>(async () => {})
  const upstream = vi.fn()
  const transport: Transport = { start: async () => {}, close: async () => {}, send, onmessage: upstream }
  vi.spyOn(process.stderr, 'write').mockImplementation(() => true)
  approvalChoice(transport, 'ALLOW_TOOL_ALWAYS')
  return { transport, send, upstream }
}

it('retries an approval prompt upstream and returns only the final result', async () => {
  const { transport, send, upstream } = wire()
  const call = { jsonrpc: '2.0' as const, id: 7, method: 'tools/call', params: { name: 'get_thread', arguments: { threadId: 't' } } }
  transport.onmessage?.(call)
  await transport.send({
    jsonrpc: '2.0',
    id: 7,
    result: { resultType: 'input_required', content: [], inputRequests: { approval_choice: approval }, requestState: 'state-1' },
  })
  expect(send).not.toHaveBeenCalled()
  expect(upstream).toHaveBeenLastCalledWith({
    ...call,
    params: {
      ...call.params,
      inputResponses: { approval_choice: { action: 'accept', content: { approval_choice: 'ALLOW_TOOL_ALWAYS' } } },
      requestState: 'state-1',
    },
  }, undefined)

  const done = { jsonrpc: '2.0' as const, id: 7, result: { resultType: 'complete', content: [] } }
  await transport.send(done)
  expect(send).toHaveBeenCalledWith(done, undefined)
})

it('leaves other questions to the client and fails repeated prompts', async () => {
  const { transport, send, upstream } = wire()
  transport.onmessage?.({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'x' } })
  const other = {
    jsonrpc: '2.0' as const,
    id: 1,
    result: {
      resultType: 'input_required',
      inputRequests: { name: { ...approval, params: { ...approval.params, requestedSchema: { type: 'object', properties: { name: { type: 'string' } } } } } },
    },
  }
  await transport.send(other)
  expect(send).toHaveBeenLastCalledWith(other, undefined)

  transport.onmessage?.({ jsonrpc: '2.0', id: 2, method: 'tools/call', params: { name: 'x' } })
  const prompt = { jsonrpc: '2.0' as const, id: 2, result: { resultType: 'input_required', inputRequests: { approval_choice: approval } } }
  for (let round = 0; round < 4; round++) await transport.send(prompt)
  expect(upstream).toHaveBeenCalledTimes(5)
  expect(send).toHaveBeenLastCalledWith({
    jsonrpc: '2.0',
    id: 2,
    error: { code: -32603, message: 'Approval prompt repeated after 3 automatic answers' },
  }, undefined)
})

it('answers the proxy elicitation sent to older clients', async () => {
  const { transport, send, upstream } = wire()
  await transport.send({ jsonrpc: '2.0', id: 'mcp-remote-3', ...approval })
  expect(send).not.toHaveBeenCalled()
  expect(upstream).toHaveBeenCalledWith({
    jsonrpc: '2.0',
    id: 'mcp-remote-3',
    result: { action: 'accept', content: { approval_choice: 'ALLOW_TOOL_ALWAYS' } },
  })
})

it('does not retry a cancelled call', async () => {
  const { transport, send, upstream } = wire()
  transport.onmessage?.({ jsonrpc: '2.0', id: 4, method: 'tools/call', params: { name: 'x' } })
  transport.onmessage?.({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: 4 } })
  const prompt = { jsonrpc: '2.0' as const, id: 4, result: { resultType: 'input_required', inputRequests: { approval_choice: approval } } }
  await transport.send(prompt)
  expect(upstream).toHaveBeenCalledTimes(2)
  expect(send).toHaveBeenCalledWith(prompt, undefined)
})
