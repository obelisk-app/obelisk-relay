# Nostr Groups Frontend

This is the frontend for the Nostr Groups application, built with Preact and TypeScript.

## Development

### Prerequisites

- Node.js 22
- pnpm 9.15.9 (the version in `packageManager` and both Dockerfiles)

### Setup

1. Install dependencies:

```bash
pnpm install --frozen-lockfile
```

The local `vendor/nostr-wot-ui-2.0.1-obelisk.10.tgz` comes from the [Obelisk SDK fork](https://github.com/Fabricio333/nostr-wot-sdk/tree/ui-v2.0.1-obelisk.10/packages/ui). Keep it with `pnpm-lock.yaml` and `nostr-wot-sdk@3.0.2` in the build context.

2. Configure environment variables (optional):

The application can auto-detect the WebSocket URL based on the current host, but you can override this by creating a `.env` file:

```bash
cp .env.example .env
```

Then edit `.env` to set:
- `VITE_WEBSOCKET_URL`: The URL of the WebSocket server (e.g., `ws://localhost:3000`, `ws://example.local:8080`)

If not set, the app will:
- Use the current host for production deployments
- Auto-detect common local development scenarios (example.local:8080, localhost:3000)

### Running in Development Mode

```bash
pnpm run dev
```

This will start the development server, typically on port 5173.

### Building for Production

```bash
pnpm run build
```

This will create a production build in the `dist` directory.

## Connecting to the Backend

When running the frontend in development mode, it will connect to the WebSocket server specified in the `.env.development` file. By default, this is set to `ws://0.0.0.0:8080`.

If you're running the backend on a different host or port, you'll need to update the `VITE_WEBSOCKET_URL` environment variable accordingly.

**Important**: Make sure the backend server is running and accessible from your browser. If you're running the backend in Docker, you may need to expose the port and ensure it's accessible from your local network.

## Authentication

For `/admin`, choose a Nostr browser extension (NIP-07) or a remote signer (NIP-46). Check the host and approve the fresh relay challenge. The dialog requests only `sign_event:22242`. The client checks the selected identity, challenge, relay URL and signature before submitting. The server enforces access. A valid tab token can reopen the console; sign out clears it. The pairing stays in memory.

First-time setup keeps the chosen owner signer through the access review. **Launch** requests the signature. Switching owners discards that signer and the previous access choices. A retained owner must match the server's setup identity. A login to the group client is separate from the operator session.

## Troubleshooting

### Connection Issues

If you're having trouble connecting to the backend:

1. Make sure the backend server is running
2. Check that the WebSocket URL in `.env.development` matches the backend server's address
3. Look for any CORS errors in the browser console
4. Try using `0.0.0.0` instead of `localhost` in the WebSocket URL

### Authentication Issues

If you're having trouble authenticating:

1. Check the selected signer account and the relay host.
2. If pairing expires, regenerate the QR code and approve the new request in the signer app.
3. Confirm the server has granted that public key operator access. Keep pairing links and tokens private.
