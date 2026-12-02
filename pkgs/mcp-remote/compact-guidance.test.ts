import { PROTOCOL_VERSION_META_KEY } from '@modelcontextprotocol/client'
import type { Transport } from '@modelcontextprotocol/client'
import { expect, it, vi } from 'vitest'
import { compactGuidance } from './compact-guidance'

it.each(['2025-11-25', '2026-07-28'])('returns guidance in the %s result format', async (version) => {
  const modern = version === '2026-07-28'
  const send = vi.fn<Transport['send']>(async () => {})
  const upstream = vi.fn()
  const transport: Transport = {
    start: async () => {},
    close: async () => {},
    send,
    onmessage: upstream,
  }
  compactGuidance(transport, 'linear')
  transport.onmessage?.({
    jsonrpc: '2.0',
    id: 1,
    method: modern ? 'server/discover' : 'initialize',
  })
  await transport.send({
    jsonrpc: '2.0',
    id: 1,
    result: { instructions: 'Full vendor instructions' },
  })
  expect(send.mock.lastCall?.[0]).toMatchObject({
    result: { instructions: expect.stringContaining('dotfiles_mcp_guidance') },
  })

  transport.onmessage?.({
    jsonrpc: '2.0',
    id: 2,
    method: 'tools/call',
    params: {
      name: 'dotfiles_mcp_guidance',
      ...(modern ? { _meta: { [PROTOCOL_VERSION_META_KEY]: version } } : {}),
    },
  })
  expect(upstream).toHaveBeenCalledTimes(1)
  expect(send.mock.lastCall?.[0]).toEqual({
    jsonrpc: '2.0',
    id: 2,
    result: {
      ...(modern ? { resultType: 'complete' } : {}),
      content: [{ type: 'text', text: 'Full vendor instructions' }],
    },
  })
})
