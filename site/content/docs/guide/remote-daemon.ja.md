---
title: 別のマシンでサンドボックスを動かす
---

kumobadにはハードウェア仮想化が必要です。Linuxでは`/dev/kvm`、MacではApple silicon。サンドボックスを操作するアプリケーションがそれのない環境(クラウドのVMや、ネストした仮想化のないVMwareのゲストなど)で動くときは、仮想化のある2台目のマシンでkumobadを動かし、TLSで接続します。信頼できないコードを、アプリケーションやそのデータとは別のホストで動かせるという利点もあります。

以下では、マシンAでアプリケーションを、マシンB(`sandboxes.example.com`)でkumobadを動かします。

## マシンBの証明書を作る

AがBに接続するときの名前を含む証明書なら、どれでも使えます。社内のCA、公開CA、このために作ったCAのどれで署名したものでも構いません。`openssl`で作る例です:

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

`subjectAltName`には、Aが使う名前とアドレスを入れます。必要な証明書に署名したら、`ca.key`はどちらのマシンにも置かないでください。

## マシンBでkumobadを起動する

```sh
KUMOBAD_TLS_CERT=/etc/kumoba/server.pem \
KUMOBAD_TLS_KEY=/etc/kumoba/server.key \
KUMOBAD_LISTEN=0.0.0.0:7788 \
KUMOBAD_PREVIEW_LISTEN=0.0.0.0:7789 \
KUMOBAD_PREVIEW_URL=https://sandboxes.example.com:7789 \
kumobad
```

これで2つのTCPリスナーが、この証明書でTLSを話します。起動時のreadyの行には`"tls":"server"`と出ます。APIの呼び出しには引き続きベアラートークンが必要です。Bの`~/.kumoba/token`をAにコピーするか、`KUMOBAD_TOKEN_FILE`を指定します。証明書を差し替えたら、再起動する代わりにkumobadへ`SIGHUP`を送ります。手順は[証明書とトークンを入れ替える](#証明書とトークンを入れ替える)にあります。systemdのユニットでの設定は[kumobadをサービスとして動かす](/service)(英語)にあります。

## マシンAから接続する

```sh
export KUMOBA_URL=https://sandboxes.example.com:7788
export KUMOBA_TOKEN_FILE=$HOME/.kumoba/b-token
export KUMOBA_CA_FILE=$HOME/.kumoba/ca.pem
kumoba run -- uname -a
```

`KUMOBA_CA_FILE`はプライベートCAのときだけ必要です。指定すると、クライアントは公開CAの代わりにそのCAを信頼します。この変数と下のクライアント証明書の変数は`https://`のURLでだけ使えます。クライアントは`127.0.0.1`と`localhost`以外への`http://`を拒否するので、トークンが暗号化されずにネットワークを通ることはありません。TypeScript SDKも同じ環境変数を読みます。オプションで渡すこともできます:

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

## クライアント証明書を必須にする

`KUMOBAD_TLS_CLIENT_CA`を指定すると、APIのリスナーは、そのファイルにあるCAのどれかが署名した証明書を出すクライアントだけを受け付けます。クライアント証明書はサーバーの証明書と同じ手順で、`extendedKeyUsage=clientAuth`にして署名します:

```sh
# マシンB
KUMOBAD_TLS_CLIENT_CA=/etc/kumoba/clients-ca.pem kumobad   # 上の設定に加えて

# マシンA
export KUMOBA_CERT_FILE=$HOME/.kumoba/client.pem
export KUMOBA_KEY_FILE=$HOME/.kumoba/client.key
kumoba list
```

SDKでは`ca`と同じように`cert`と`key`を渡します。証明書のないクライアントや、別のCAが署名した証明書を出すクライアントは、kumobadがリクエストを読む前のTLSハンドシェイクで拒否され、kumobadは`tls_refused`を記録します(10秒に1行までで、記録しなかった拒否の数も出します)。この場合もトークンは必要です。

kumobadは証明書失効リストを確認しません。クライアント証明書を失効させるには、残すクライアントに新しいCAで証明書を発行し、そのCAを`KUMOBAD_TLS_CLIENT_CA`のファイルに書いてkumobadへ`SIGHUP`を送ります。失効させたクライアントの新しいハンドシェイクはそれ以降失敗しますが、すでに開いている接続は閉じるまで残ります。それも切るにはkumobadを再起動します。失効させたクライアントもトークンがなければ接続できません。証明書と一緒にトークンが漏れたおそれがあるときは、下の手順でトークンも入れ替えます。トークンはリクエストのたびに確認しますが、古いトークンで開いたシェルやライブビューは、閉じるかkumobadを再起動するまで動き続けます。入れ替える前に発行したプレビューとデスクトップのリンクも、期限が切れるまで(長くて1時間)使えます。

## 証明書とトークンを入れ替える

kumobadは`SIGHUP`を受け取ると、証明書、鍵、クライアントCA、トークンのファイルを読み直します(`kill -HUP <pid>`、または[kumobadをサービスとして動かす](/service)(英語)の`ExecReload`を設定して`systemctl reload kumobad`)。新しいTLSハンドシェイクと新しいリクエストには新しいファイルが使われます。開いている接続、シェル、ライブビューはそのまま続き、サンドボックスも止まりません。証明書と合わない鍵や32バイトより短いトークンなど、読み込めないファイルがあると何も変わりません。kumobadは古い証明書か古いトークンを使い続け、理由を記録します。読み直すたびに`token_reloaded`の行を、TLSを使っていれば`tls_reloaded`の行も、`"ok": true`か、`"ok": false`と`error`つきで記録します。値そのものは記録しません。kumobadは起動したときのパスのファイルを読むので、変数を変えたときは再起動が必要です。

証明書を入れ替えるには、新しい証明書と鍵を古いファイルに上書きしてから`SIGHUP`を送ります。署名したCAを信頼するクライアントは、これまでどおり接続できます。

クライアントが拒否される瞬間なしにトークンを入れ替えるには、`KUMOBAD_TOKEN_FILE_NEXT`に2つ目のファイルを指定してkumobadを起動しておきます。このファイルはまだなくてもかまいません。トークンのファイルは、kumobadが読む前に丸ごと書き終えておきます。同じディレクトリの一時ファイルに書いて`chmod 600`し、`mv`で置き換えれば、読み直しで書きかけのトークンを読むことはありません。トークンのファイルをグループやほかのユーザーが読めるときは、起動時と読み直すたびに、kumobadがパスとモードつきで`token_file_readable`を記録します。

1. 新しいトークンをそのファイルに書き、`SIGHUP`を送ります。kumobadは古いトークンと新しいトークンの両方を受け付けます。
2. すべてのクライアントを新しいトークンに切り替えます。
3. 新しいトークンをトークンのファイルに書き、次のトークンのファイルを消して`SIGHUP`を送ります。それ以降、古いトークンは拒否されます。

## フリート用にホストを準備する

`kumobad host init`は、証明書を手で作らずにマシンBをkumobadホストのフリート用に準備します。kumobadを動かすユーザーで、サービスと同じ`KUMOBA_HOME`、`KUMOBAD_STATE_DIR`、リッスンの変数を設定して実行します。そうしないと、ファイルやコードがデーモンの見ない場所に作られます:

```sh
kumobad host init --address sandboxes.example.com
```

次のファイルを`$KUMOBA_HOME/tls/`に書きます。どれもモード0600で、ディレクトリは0700です:

- `server.pem`と`server.key`: `--address`の名前(複数あればフラグを繰り返します)、マシンのホスト名、IPv4アドレス、`localhost`、`127.0.0.1`、`::1`を含む自己署名証明書。最初の`--address`が、ペアリングコードに入る名前になります。
- `client-ca.pem`と`client-ca.key`: ペアリングしたフリートに渡すクライアント証明書だけに署名するCA。
- `host.json`: そのアドレスと、証明書が含む名前。

最後にペアリングコードを標準出力に出します。もう一度実行すると鍵はそのままで、新しいコードを出します。証明書が含まない`--address`を渡すとエラーになり、`--force`を付けると両方の鍵と証明書を作り直し、使われていないペアリングコードをすべて無効にします。このときはすべてのフリートがペアリングし直します。

`KUMOBAD_TLS_CERT`、`KUMOBAD_TLS_KEY`、`KUMOBAD_TLS_CLIENT_CA`がどれも未設定で、`$KUMOBA_HOME/tls/host.json`があれば、kumobadはこれらのファイルを使います。`KUMOBAD_LISTEN`や`KUMOBAD_PREVIEW_LISTEN`の指定がなければ、APIは`0.0.0.0:7788`で、プレビューは`0.0.0.0:7789`でリッスンします。`KUMOBAD_PREVIEW_URL`がなければプレビューのリンクは`https://<アドレス>:7789`になり、Unixソケットも使えます。ポートが使用中ならkumobadは起動を止めます。readyの行には`"tls":"mutual"`と`"pairing":true`が出ます。最初の`host init`のあとはkumobadを再起動します。`--force`のあとは`SIGHUP`で足ります。

### ペアリングコード

`kumobad host pair-code`は新しいコードを出します。コードは`kfp1.`のあとにbase64urlのJSONが続きます:

```json
{"url": "https://sandboxes.example.com:7788", "previewUrl": "https://sandboxes.example.com:7789", "fingerprint": "<server.pemの証明書のSHA-256、16進>", "pairingToken": "..."}
```

トークンは1回だけ使え、1時間で期限が切れます。kumobadはそのSHA-256だけを`$KUMOBAD_STATE_DIR/pairing-tokens.json`に保存します。使われるまでは、コードをパスワードと同じように扱ってください。

### コードでペアリングする

証明書をまだ持たないクライアントもAPIのリスナーとのTLSハンドシェイクを終えられますが、その接続でkumobadが答えるのは`POST /v1/pair`だけです。`/healthz`やプレビューのリンクも含め、ほかのリクエストはすべて403で、接続は閉じられます。別のCAが署名したクライアント証明書は、これまでどおりハンドシェイクで拒否され、Unixソケットは影響を受けません。手でペアリングするには、コードのトークンを`$TOKEN`に入れて次のようにします:

```sh
openssl s_client -connect sandboxes.example.com:7788 </dev/null 2>/dev/null | openssl x509 > host.pem
openssl x509 -in host.pem -outform der | shasum -a 256    # コードのfingerprintと同じはず
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes \
  -subj /CN=fleet -keyout fleet.key -out fleet.csr
jq -n --arg token "$TOKEN" --rawfile csr fleet.csr \
  '{pairingToken: $token, csr: $csr, name: "fleet-a"}' |
  curl --cacert host.pem -H 'content-type: application/json' -d @- \
    https://sandboxes.example.com:7788/v1/pair
```

応答には`certificate`、`caCertificate`、ベアラートークンの`token`、`hostId`、`name`、`notAfterMs`が入ります。kumobadは証明書にクライアントCAで署名します。有効期間は1年、用途はクライアント認証だけで、共通名は`name`です。CSRからは公開鍵だけを使います。証明書、`fleet.key`、トークンは[クライアント証明書を必須にする](#クライアント証明書を必須にする)と同じように使います。kumobadは名前つきで`paired`を記録します。間違った、使用済みの、または期限切れのトークンには403で答えて`pair_refused`を記録します。1つのアドレス(IPv6では1つの/64)から1分以内にそれが5回あると、その1分が過ぎるまで、そこからの間違ったトークンには`Retry-After`つきの429 `rate_limited`で答えます。有効なトークンは常にペアリングできます。ペアリングしたフリートの証明書を無効にするには、`kumobad host init --force`を実行して`SIGHUP`を送ります。残すフリートはペアリングし直します。kumobadが新しいファイルを読み込むまで、ペアリングは503 `unavailable`で答えてコードを使わずに残すので、リスナーが拒否する証明書を渡すことはありません。`--force`は新しいファイルを`tls`の隣の`tls.new`に書いてからディレクトリを入れ替えるので、途中で止まっても古いファイルが残り、次の`host init`が後始末をします。

## プレビューとライブビューを開く

`expose`と`desktop`のリンクは`KUMOBAD_PREVIEW_URL`、ここでは`https://sandboxes.example.com:7789`を指します。開くブラウザがその証明書を信頼している必要があります。プライベートCAなら、`ca.pem`をブラウザかシステムの信頼する証明書に追加します。ブラウザは普通クライアント証明書を持たないので、プレビューのリスナーはクライアント証明書を求めません。リンクには署名があり、1つのサンドボックスとポートに限られ、期限が切れます。パスワードと同じように扱って共有してください。

プレビューのポートに届く人なら誰でもリンクを試せますが、開けるのは有効で期限内のリンクだけです。それでも、ファイアウォールやセキュリティグループで、ポート7788と7789に届くマシンを必要なものだけに絞ってください。詳しくは[セキュリティモデル](/security)(英語)を参照してください。

## マシンBのサンドボックスを追う

複数のマシンを管理するクライアント、たとえばサンドボックスの利用時間を集計するクライアントは、すべてのサンドボックスを何度も一覧する代わりに、各マシンのイベントフィードを読めます。

```sh
kumoba events --limit 100
```

サンドボックスの作成、起動、停止(理由つき)、削除が正確な時刻とともに並びます。kumobadは削除したサンドボックスの分も含めて72時間分を保持します。次回は返ってきた`nextCursor`を`--cursor`に渡すと、新しいものだけが返ります。カーソルはkumobadを再起動しても使えます。各マシンのフィードはそのマシンが記録した順で、`atMs`の順ではありません。カーソルは発行したフィードでだけ続きを読めます。別のマシンのカーソルを渡すと、kumobadは最も古いイベントから返し、`"reset": true`を付けます。詳しくは[イベント](/http-api#events)(英語)を参照してください。

満杯のマシンで枠を空けるときは、誰も使っていない起動中のサンドボックスを尋ねます。

```sh
kumoba list --idle --idle-for-ms 600000
```

自動停止と同じ判定を使います。開いているコマンド、シェル、転送、プレビュー、ライブビューがなく、10分間操作がないものだけが返ります。ライブビューが開いているサンドボックスは、どれだけ静かでも使用中として扱われ、`activeOperations`と`openPreviews`にそれが表れます。

一覧を取ってから停止するまでの間に、誰かがそのサンドボックスを使い始めることがあります。まだ使われていない場合だけ停止するようにすれば、間に合わなかった停止は相手の作業を止めずに`not_idle`で失敗します:

```sh
kumoba stop "$id" --if-idle-for-ms 600000
```

## kumobadが拒否する設定

- TLSが無効なときの、ループバック以外の`KUMOBAD_LISTEN`や`KUMOBAD_PREVIEW_LISTEN`。kumobadは起動時に止まり、`KUMOBAD_TLS_CERT`と`KUMOBAD_TLS_KEY`を指定するよう表示します。
- `KUMOBAD_TLS_CERT`と`KUMOBAD_TLS_KEY`の片方だけ、証明書と合わない鍵、それらのない`KUMOBAD_TLS_CLIENT_CA`。
- `KUMOBAD_PREVIEW_URL`のない、`0.0.0.0`や`[::]`のプレビューのリスナー。リンクにはブラウザが開けるアドレスが必要だからです。

TLSの設定がなければ何も変わりません。Unixソケット、`127.0.0.1:7788`、`127.0.0.1:7789`は、このマシンだけにプレーンなHTTPで応答します。TLSの設定があっても、UnixソケットはプレーンなHTTPのままで、ソケットを開けるユーザーだけが使えます。
