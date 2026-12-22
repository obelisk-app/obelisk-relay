import { useState } from 'preact/hooks'
import { GuidedLoginModal, type LoginAccount } from '@nostr-wot/ui'
import { NIP46_RELAYS } from '../../constants'
import { adminApi } from '../../services/AdminApiClient'
import { signAdminAuthEvent } from './adminSigner'
import { LOGIN_METHOD_ICONS } from './loginIcons'

export const AdminAuth = ({ onAuthenticated }: { onAuthenticated: () => void }) => {
  const [open, setOpen] = useState(false)
  const title = 'Sign in as relay admin'
  async function authenticate({ signer, pubkey, signal }: LoginAccount) {
    const event = await signAdminAuthEvent(signer, pubkey, signal)
    signal.throwIfAborted()
    await adminApi.authenticate(event, signal)
    if (!signal.aborted) onAuthenticated()
  }

  return (
    <div class="min-h-screen lc-grid-bg flex items-center justify-center px-4" style={{ backgroundColor: 'var(--color-bg-primary)' }}>
      <div class="max-w-md w-full lc-card lc-glow p-8">
        <h1 class="text-2xl font-bold mb-2 lc-glow-text" style={{ color: 'var(--color-accent)' }}>Obelisk Relay</h1>
        <p class="text-sm mb-6" style={{ color: 'var(--color-text-secondary)' }}>
          Sign one challenge for {window.location.host} with an authorized admin account.
        </p>
        <button type="button" class="lc-pill-primary w-full" onClick={() => setOpen(true)}>{title}</button>
      </div>
      <GuidedLoginModal open={open} onClose={() => setOpen(false)} onComplete={authenticate}
        title={title} subtitle={window.location.host} methods={['nip07', 'nip46']}
        hideUnavailableNip07 noExtensionCta={false} methodIcons={LOGIN_METHOD_ICONS}
        nip46Relays={[...NIP46_RELAYS]} nip46Perms="sign_event:22242"
        nip46Metadata={{ name: 'Obelisk Relay Admin', url: window.location.origin }}
        guide={{
          methods: {
            nip07: { label: 'Browser extension', hint: 'Use your Nostr extension' },
            nip46: { label: 'Signer app', hint: 'Scan a QR code or paste a bunker link' },
            import: { label: '', hint: '' }, generate: { label: '', hint: '' },
          },
          dialogLabel: title, closeLabel: 'Close', fileIcon: null, setup: () => null,
          translate: text => text,
          errorMessage: () => 'Sign-in failed. Check your admin account and approve the relay challenge to try again.',
          stepHeader: (_, back) => <button type="button" class="nui-back" onClick={back}>Back</button>,
        }} />
    </div>
  )
}
