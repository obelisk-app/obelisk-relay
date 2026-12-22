import type { NostrSigner } from 'nostr-wot-sdk/signers'
import { getEventHash, verifyEvent } from 'nostr-tools'
import { adminApi } from '../../services/AdminApiClient'

export const relayAuthUrl = () => window.location.origin.replace(/^http/, 'ws')

/** Sign only the current challenge with the account selected for this request. */
export async function signAdminAuthEvent(signer: NostrSigner, pubkey: string, signal: AbortSignal) {
  signal.throwIfAborted()
  const { challenge } = await adminApi.getChallenge(signal)
  signal.throwIfAborted()
  if (!challenge || typeof challenge !== 'string') throw new Error('Missing relay challenge.')
  const request = {
    kind: 22242, pubkey, created_at: Math.floor(Date.now() / 1000), content: '',
    tags: [['relay', relayAuthUrl()], ['challenge', challenge]],
  }
  const expected = getEventHash(request)
  const expiry = AbortSignal.timeout(30_000)
  const sign = async () => {
    const current = await signer.getPublicKey()
    signal.throwIfAborted()
    expiry.throwIfAborted()
    if (current !== pubkey) throw new Error('The signer changed accounts. Choose the owner again.')
    const event = await signer.signEvent(request)
    signal.throwIfAborted()
    if (event.pubkey !== pubkey || getEventHash(event) !== expected || !verifyEvent(event)) {
      throw new Error('The signer did not sign this relay challenge with the selected account.')
    }
    return event
  }
  return Promise.race([sign(), new Promise<never>((_, reject) => {
    expiry.addEventListener('abort', () => reject(new Error('Signer timed out. Reconnect and try again.')), { once: true })
  })])
}
