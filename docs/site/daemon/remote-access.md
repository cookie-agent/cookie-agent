# Remote access

Reach a daemon from other machines: listen on another address with TLS, or
forward its port through SSH, a private network, or a tunnel. The `[server]`
keys are in [Server](../engine/server.md).

## Listening on other addresses

For clients and runtimes on other machines, `cookie daemon` takes:

| Option | Meaning |
|---|---|
| `--listen <addr:port>` | Bind this address instead, such as `0.0.0.0:7419`. Without TLS the token crosses the network in the clear, so a plaintext listener belongs on a private network such as a VPN. Conflicts with `--port`. |
| `--tls-cert <path>`, `--tls-key <path>` | Serve `wss` with this PEM certificate chain and private key; the ready line then shows a `wss://` URL. Both or neither. |

The daemon serves clients on `/ws` and [dial-in runtimes](../runtimes/dial-in.md)
on `/runtime?id=<runtime ID>`. Clients present the daemon's token, and
runtimes the runtime token or the client token; see
[Daemon authentication token](security.md#daemon-authentication-token).

## Web clients

A page in a browser connects with the token in its handshake. The daemon
takes it from any origin: the daemon's own page, a page served elsewhere, or
the daemon's page behind a proxy, which a browser reports under the proxy's
origin. The token is the guard, so keep it secret. A page served over HTTPS
can only connect with `wss://`, so it needs the daemon's TLS options or a
proxy that provides them.

## Forwarding and tunnels

The [web page](../clients/web.md) and `/ws` share one port, so forwarding that
port forwards both. The page then finds the daemon at its own address.

- **An SSH tunnel:** `ssh -L 7419:127.0.0.1:7419 host`. Open
  `http://127.0.0.1:7419/`.
- **Tailscale Serve** gives the loopback daemon an HTTPS address on the
  tailnet without listening anywhere else: `tailscale serve --bg 7419`
  serves `https://<host>.<tailnet>.ts.net/`. An HTTPS
  page can be [installed as an app](../clients/web.md#installing-as-an-app)
  on a phone.
  Turn it off with `tailscale serve reset`, which clears every Serve
  mapping on that machine; `tailscale serve status` lists what is set up
  first. To drop only this one, use `tailscale serve --https=443 off`.
- **Tailscale or a LAN.** Run `cookie daemon --listen 0.0.0.0:7419` and
  open its address, such as `http://100.101.102.103:7419/`.
  Without TLS the token crosses the network in the clear, so keep this to a
  private network.
- **A tunnel such as cloudflared** gives an HTTPS address, such as
  `https://cookie.example.com`. Point it at the daemon's port.
  - A page served over HTTPS connects with `wss://`. The tunnel provides
    that.
  - A proxy may serve the daemon under a subpath, such as
    `https://example.com/cookie/`. The page then connects to
    `wss://example.com/cookie/ws`.
  - Stop the tunnel with the tool that started it: end the `cloudflared`
    process, and, if you installed it as a service
    (`cloudflared service install`), run `cloudflared service uninstall`.
    Delete the tunnel and its DNS record in Cloudflare, or the name keeps
    pointing at nothing.

## Public share links

A [share link](../sessions/sharing.md), of an asset or a conversation, is
meant for people who have no token, so it must be reachable from the internet. Exposing the daemon's
own port would expose its connect screen and `/ws` too. Instead, give the
public paths a port of their own, which serves share links (`/s/…`) and
webhooks (`/hooks/…`) and nothing else, and put only that port on the
internet:

```toml
[public]
url = "https://share.example.com"
listen = "127.0.0.1:7420"
```

It takes effect at once, without a restart. Then point a public tunnel at
`127.0.0.1:7420`:

- **cloudflared**, with a hostname of its own in the tunnel's
  `config.yml`:

  ```yaml
  ingress:
    - hostname: share.example.com
      service: http://127.0.0.1:7420
    - service: http_status:404
  ```

- **Tailscale Funnel**, on one of the ports Funnel allows (443, 8443, or
  10000). Use another port than the one `tailscale serve` gives the daemon's
  page, so the page stays on the tailnet:

  ```sh
  tailscale funnel --bg --https=8443 127.0.0.1:7420
  ```

  Set `[public] url` to `https://<host>.<tailnet>.ts.net:8443`. Turn it off
  with `tailscale funnel --bg --https=8443 off`.

Links still open on the daemon's own address too, for whoever reaches it.
Without a public address, a link works only where the page can be reached;
the share dialog says so, and its **Set up URL** makes these settings
for you, as does the last step of
[setting up](../clients/web.md#setting-up-a-daemon) in every client. Both
show the tunnel lines above and check that the URL reaches the daemon.
