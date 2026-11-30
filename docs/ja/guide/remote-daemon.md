# 別のマシンでサンドボックスを動かす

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

## プレビューとライブビューを開く

`expose`と`desktop`のリンクは`KUMOBAD_PREVIEW_URL`、ここでは`https://sandboxes.example.com:7789`を指します。開くブラウザがその証明書を信頼している必要があります。プライベートCAなら、`ca.pem`をブラウザかシステムの信頼する証明書に追加します。ブラウザは普通クライアント証明書を持たないので、プレビューのリスナーはクライアント証明書を求めません。リンクには署名があり、1つのサンドボックスとポートに限られ、期限が切れます。パスワードと同じように扱って共有してください。

プレビューのポートに届く人なら誰でもリンクを試せますが、開けるのは有効で期限内のリンクだけです。それでも、ファイアウォールやセキュリティグループで、ポート7788と7789に届くマシンを必要なものだけに絞ってください。詳しくは[セキュリティモデル](/security)(英語)を参照してください。

## マシンBのサンドボックスを追う

複数のマシンを管理するクライアント、たとえばサンドボックスの利用時間を集計するクライアントは、すべてのサンドボックスを何度も一覧する代わりに、各マシンのイベントフィードを読めます。

```sh
kumoba events --limit 100
```

サンドボックスの作成、起動、停止(理由つき)、削除が正確な時刻とともに並びます。kumobadは削除したサンドボックスの分も含めて72時間分を保持します。次回は返ってきた`nextCursor`を`--cursor`に渡すと、新しいものだけが返ります。カーソルはkumobadを再起動しても使えます。各マシンのフィードはそのマシンが記録した順で、`atMs`の順ではありません。カーソルは発行したフィードでだけ続きを読めます。別のマシンのカーソルを渡すと、kumobadは最も古いイベントから返し、`"reset": true`を付けます。詳しくは[イベント](/http-api#events)(英語)を参照してください。

## kumobadが拒否する設定

- TLSが無効なときの、ループバック以外の`KUMOBAD_LISTEN`や`KUMOBAD_PREVIEW_LISTEN`。kumobadは起動時に止まり、`KUMOBAD_TLS_CERT`と`KUMOBAD_TLS_KEY`を指定するよう表示します。
- `KUMOBAD_TLS_CERT`と`KUMOBAD_TLS_KEY`の片方だけ、証明書と合わない鍵、それらのない`KUMOBAD_TLS_CLIENT_CA`。
- `KUMOBAD_PREVIEW_URL`のない、`0.0.0.0`や`[::]`のプレビューのリスナー。リンクにはブラウザが開けるアドレスが必要だからです。

TLSの設定がなければ何も変わりません。Unixソケット、`127.0.0.1:7788`、`127.0.0.1:7789`は、このマシンだけにプレーンなHTTPで応答します。TLSの設定があっても、UnixソケットはプレーンなHTTPのままで、ソケットを開けるユーザーだけが使えます。
