# Run sandboxes on another machine

kumobad needs hardware virtualization: `/dev/kvm` on Linux, or an Apple silicon Mac. When the application that drives sandboxes runs somewhere without it, such as a cloud VM or a VMware guest without nested virtualization, run kumobad on a second machine that has it and reach it over TLS. It also keeps untrusted code on a host apart from your application and its data.

Below, machine A runs your application and machine B runs kumobad at `sandboxes.example.com`.

## Make a certificate for machine B

Any certificate whose names cover how A reaches B works: one from your company's CA, from a public CA, or from a CA you make for this. To make one with `openssl`:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 3650 \
  -subj "/CN=kumoba CA" -keyout ca.key -out ca.pem \
  -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
openssl req -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -subj "/CN=sandboxes.example.com" -keyout server.key -out server.csr
printf 'subjectAltName=DNS:sandboxes.example.com,IP:192.0.2.10\nextendedKeyUsage=serverAuth\n' > server.ext
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 825 \
  -extfile server.ext -out server.pem
```

Put the names and addresses A uses in `subjectAltName`. Keep `ca.key` off both machines once you have signed what you need.

## Start kumobad on machine B

```sh
KUMOBAD_TLS_CERT=/etc/kumoba/server.pem \
KUMOBAD_TLS_KEY=/etc/kumoba/server.key \
KUMOBAD_LISTEN=0.0.0.0:7788 \
KUMOBAD_PREVIEW_LISTEN=0.0.0.0:7789 \
KUMOBAD_PREVIEW_URL=https://sandboxes.example.com:7789 \
kumobad
```

Both TCP listeners now speak TLS with that certificate. The ready line says `"tls":"server"`. The bearer token is still required on every API call: copy `~/.kumoba/token` from B to A, or set `KUMOBAD_TOKEN_FILE`. A certificate is read once at startup, so restart kumobad after you replace it. [Run kumobad as a service](/service) shows the same settings in a systemd unit.

## Connect from machine A

```sh
export KUMOBA_URL=https://sandboxes.example.com:7788
export KUMOBA_TOKEN_FILE=$HOME/.kumoba/b-token
export KUMOBA_CA_FILE=$HOME/.kumoba/ca.pem
kumoba run -- uname -a
```

`KUMOBA_CA_FILE` is needed only for a private CA. When it is set, the client trusts that CA instead of the public ones. It and the client certificate variables below apply only to an `https://` URL, and the clients refuse `http://` to any host but `127.0.0.1` or `localhost`, so the token never crosses the network unencrypted. The TypeScript SDK reads the same variables, or takes the values as options:

```ts
import { readFileSync } from "node:fs";
import { Kumoba } from "kumoba";

const kumoba = new Kumoba({
  url: "https://sandboxes.example.com:7788",
  token: readFileSync("/etc/app/kumoba-token", "utf8").trim(),
  ca: readFileSync("/etc/app/kumoba-ca.pem"),
});
await kumoba.run("echo hello from B");
```

## Require client certificates

With `KUMOBAD_TLS_CLIENT_CA`, the API listener accepts only clients that present a certificate signed by one of the CAs in that file. Sign a client certificate the same way as the server's, with `extendedKeyUsage=clientAuth`, then:

```sh
# machine B
KUMOBAD_TLS_CLIENT_CA=/etc/kumoba/clients-ca.pem kumobad   # plus the settings above

# machine A
export KUMOBA_CERT_FILE=$HOME/.kumoba/client.pem
export KUMOBA_KEY_FILE=$HOME/.kumoba/client.key
kumoba list
```

The SDK takes `cert` and `key` the same way it takes `ca`. A client without a certificate, or with one another CA signed, is refused during the TLS handshake, before kumobad reads the request, and kumobad logs `tls_refused` (at most once every 10 seconds, with a count of the refusals it left out). The token is still required.

kumobad does not check certificate revocation lists. To revoke a client certificate, issue the clients you keep certificates from a new CA, point `KUMOBAD_TLS_CLIENT_CA` at that CA and restart kumobad. A revoked client still needs the token as well; if the token may have leaked along with the certificate, replace the token file and restart too.

## Open previews and the live view

`expose` and `desktop` links point at `KUMOBAD_PREVIEW_URL`, here `https://sandboxes.example.com:7789`. A browser that opens them has to trust the certificate: with a private CA, add `ca.pem` to the browser's or the system's trusted certificates. The preview listener never asks for a client certificate, since browsers usually have none. Its links are signed, bound to one sandbox and port, and expire, so share them like passwords.

Anyone who can reach the preview port can try links, and only a valid, unexpired link opens anything. Still, let only the machines that need them reach port 7788 and port 7789, with a firewall or security group. See the [Security model](/security).

## Follow the sandboxes on machine B

A client that tracks several machines, for example to bill sandbox time, can read each machine's event feed instead of listing every sandbox again and again:

```sh
kumoba events --limit 100
```

It lists every sandbox being created, started, stopped (with the reason) and deleted, with exact times. kumobad keeps 72 hours of them, those of deleted sandboxes included. Next time pass the `nextCursor` it returned as `--cursor` to get only what is new; the cursor stays valid when kumobad restarts. Each machine's feed is in the order that machine recorded it, not `atMs` order, and a cursor only reads on in the feed it came from: given another machine's cursor, kumobad starts from its oldest event and says `"reset": true`. See [Events](/http-api#events).

## What kumobad refuses

- A `KUMOBAD_LISTEN` or `KUMOBAD_PREVIEW_LISTEN` that is not a loopback address while TLS is off. kumobad stops at startup and names `KUMOBAD_TLS_CERT` and `KUMOBAD_TLS_KEY`.
- One of `KUMOBAD_TLS_CERT` and `KUMOBAD_TLS_KEY` without the other, a key that does not match the certificate, or `KUMOBAD_TLS_CLIENT_CA` without them.
- A preview listener on `0.0.0.0` or `[::]` without `KUMOBAD_PREVIEW_URL`, since links need an address browsers can open.

Without the TLS settings nothing changes: the Unix socket, `127.0.0.1:7788` and `127.0.0.1:7789` speak plain HTTP to this machine only. With them, the Unix socket still speaks plain HTTP, and only to users who can open it.
