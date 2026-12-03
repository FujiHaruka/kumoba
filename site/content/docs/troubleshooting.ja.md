---
title: トラブルシューティング
---

## インストーラーがlibkrunが見つからないと表示する(macOS)

Homebrewでインストールしてから、インストーラーをもう一度実行します:

```sh
brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd
```

## `/dev/kvm`に書き込めない(Linux)

kumobadにはKVMが必要です。自分のユーザーを`kvm`グループに追加して、再ログインします:

```sh
sudo usermod -aG kvm "$USER"
```

クラウドのVMでは、インスタンスタイプがネストされた仮想化に対応しているか確認してください。

## インストーラーがイメージを展開できない

ディスクの空き容量が不足しています。`default`イメージの展開には約2GB必要です。空き容量を確保してから、インストーラーをもう一度実行してください。途中まで書き込まれたファイルはインストーラーが削除します。

## Macで`default`イメージが2GBより大きい

`du -h ~/.kumoba/images/default.raw`が約4.7GBを示す場合、そのイメージは古いインストーラーで展開されたものです。APFSが、イメージの中身1.5GBに加えて約3GBのゼロを保存しています。インストーラーをもう一度実行してください:

```sh
curl -fsSL https://kumoba.dev/install.sh | bash
```

数秒でゼロの領域をその場で解放し、イメージの中身は1バイトも変わりません。既存のサンドボックスはそれぞれ自分のコピーオンライトのディスクを持つので、そのまま動きます。新しいサンドボックスには、kumobadがイメージの新しいコピーを作ります。

## `kumoba: Cannot reach kumobad`と表示される

kumobadが起動していないか、CLIが別の場所を見ています。`kumobad`で起動してください。独自の設定でkumobadを動かしている場合は、`KUMOBA_URL`と`KUMOBA_TOKEN`でCLIの接続先を指定します。この場合、CLIは終了ステータス3で終わります。

## `No kumobad token`と表示される

kumobadは初回の起動時に`~/.kumoba/token`を作ります。一度起動するか、`KUMOBA_TOKEN`を設定してください。

## デスクトップのリンクが開かない、またはkumobadが`preview_listen_skipped`を記録する

ポート7789を別のプログラムが使っているため、ブラウザ用のリンクを提供できません。ポートを空けるか、別のポートを指定します: `KUMOBAD_PREVIEW_LISTEN=127.0.0.1:7790 kumobad`。ポート7788が使われているときは`listen_skipped`が記録されますが、CLIとSDKはソケット経由で動作し続けます。

## kumobadが応答しなくなり、`connections_full`を記録する

そのリスナーの接続枠がすべて使われています。クライアントが多いか、開いたままのシェル、ライブビュー、WebSocketが枠を使っています。新しい接続は、どれかが閉じるまで待ちます。使っていないものを閉じるか、kumobadのオープンファイル数のハード上限(`ulimit -Hn`、systemdでは`LimitNOFILE=`)を上げてください。各リスナーはその8分の1を使います。

## `is not a loopback address, so kumobad serves it only over TLS`と表示される

kumobadがループバック以外のアドレスで待ち受けるのはTLSのときだけです。`KUMOBAD_TLS_CERT`と`KUMOBAD_TLS_KEY`を指定するか、`127.0.0.1`で待ち受けます。[別のマシンでサンドボックスを動かす](/ja/guide/remote-daemon)を参照してください。

## `TLS with kumobad ... failed`や`closed the TLS connection`と表示される

`invalid peer certificate: UnknownIssuer`(TypeScript SDKでは`unable to verify the first certificate`)は、クライアントがデーモンの証明書を信頼していないという意味です。署名したCAを`KUMOBA_CA_FILE`に指定します。証明書に含まれない名前やアドレスで接続したときも同じように失敗します。`CertificateRequired`や`UnknownCA`は、デーモンがクライアント証明書を求めているという意味です。`KUMOBAD_TLS_CLIENT_CA`のCAが署名した証明書と鍵を、`KUMOBA_CERT_FILE`と`KUMOBA_KEY_FILE`に指定します。kumobadは拒否したハンドシェイクを`tls_refused`として記録します。記録は10秒に1行までで、`suppressed`は前の行から記録しなかった拒否の数です。

## `the sandbox started with its network blocked; stop it to turn the network on`と表示される

kumobad 0.11と0.12では、ネットワークを`blocked`にして起動したサンドボックスのネットワークを起動中に有効にできません。[アップグレード](/guide/upgrade)するか、`kumoba stop <id>`、`kumoba update`、`kumoba start <id>`の順に実行してください。それより新しいkumobadは、起動中のサンドボックスのネットワークをどのモードからでもすぐに変更します。0.10以前のkumobadは、起動中のサンドボックスへのネットワークの変更をすべて`stop the sandbox before changing its network`で拒否します。

## `this sandbox's image has no shell support`と表示される

kumoba 0.3より前のイメージから作られたサンドボックスです。アップグレードしてから、新しいイメージでサンドボックスを作り直してください。

## `shell is interactive: use the kumoba CLI 0.3 or later`と表示される

お使いのCLIは`kumoba shell`に対応する前のバージョンです。インストーラーか`npm install -g kumoba@latest`で最新版をインストールしてください。

## `the new network reaches none of the hosts of secret ...`と表示される

新しいネットワークがサンドボックスのシークレットのどれかのホストに1つも届かないため、kumobadは元のネットワークのままにしました。それでも狭めるには、`kumoba update`に`--drop-unreachable-secrets`を付けてください(APIでは`"dropUnreachableSecrets": true`、TypeScript SDKでは`dropUnreachableSecrets: true`)。届かなくなるシークレットの削除と新しいネットワークの適用が1回で行われます。詳しくは[Narrow the network and drop secrets in one call](/http-api#narrow-the-network-and-drop-secrets-in-one-call)を参照してください。

## `pip install`が`externally-managed-environment`で失敗する

kumoba 0.2.2より前のイメージです。アップグレードすると、`pip install`をそのまま使えるイメージになります。

## `exec`で起動したサーバーがすぐに止まる

`exec`は、コマンドが終わるとそのコマンドが起動したプロセスも止めます。動かし続けるプロセスは`setsid`で起動してください。

## バックグラウンドのプロセスの出力が返ってこない

コマンドが、出力を開いたままのプロセスをバックグラウンドに残しています(例: `sh -c 'make; ./server &'`)。`exec`はコマンドが終わってから 0.25 秒だけ出力を読み続け、それまでに届いた分を返して読むのをやめます。そのあとにそのプロセスが書いた分は返らず、`truncated`にも数えられません。出力は`./server > /tmp/server.log 2>&1 &`のようにファイルへ送り、そのファイルを読んでください。

## コマンドが終了ステータス141で途切れる

`kumoba exec`や`kumoba run`の出力を読む側が、途中でパイプを閉じました(例: `kumoba exec <id> -- cat big.log | head`)。パイプが閉じられたときの通常の終了ステータスです。

## macOS サンドボックスのライブビューが開かない

macOS サンドボックスで `kumoba desktop` を実行すると、`the live view did not start` と、かっこの中に理由が表示されます。

- **`kumoba-view-host is missing`**: macOS サンドボックスの画面を表示するエンジンが `kumobad` の隣にありません。インストールスクリプトはそこに置きますが、`cargo install` でビルドした `kumobad` にはありません。[リポジトリからビルドする](/install#build-the-live-view-engine-for-macos-sandboxes)か、`KUMOBAD_VIEW` に場所を設定してください。
- **`the live view needs kumobad to run inside a logged-in desktop session`**: `kumobad` を SSH から起動したか、起動時のデーモンとして動かしています。ログイン中のデスクトップセッションのターミナルから起動してください。
- **`too many live views are open on this sandbox`**: 1 つの macOS サンドボックスを同時に見られるページは 8 つまでです。いくつか閉じてください。

貼り付け、コピー、US 配列にない文字の入力には、サンドボックスのデスクトップに誰かがログインしている必要があります。ログイン前は何も起きず、`~/.kumoba/state/runtime/sandboxes/<id>/worker.log` に `nobody is signed in to the sandbox's desktop` と記録されます。

ページが開いて macOS のログイン画面が表示される場合、それがサンドボックスの画面です。まだ誰もログインしていません。`~/.kumoba/images/macos/password` のパスワードで `kumoba` としてログインしてください。

## サンドボックスの作成に数分かかる

kumobad がイメージをコピーしています。`kumoba info` で `diskMode` と、イメージごとの `baseReady` を確認してください。`diskMode` が `layer` か `reflink` で `baseReady` が `false` のときは、イメージの現在の版の共有コピーがまだありません。kumobad は起動後とイメージが変わった後にバックグラウンドで作り、それより先に来た作成はその場で作ります。以降の作成はミリ秒で終わります。共有コピーがいつまでもできないときは、kumobad のログに理由が出ます。`neededMib`、`freeMib`、`minFreeMib` を含む `base_skipped` の行は、コピーすると空きが `minFreeMib`（`KUMOBAD_MIN_FREE_DISK_MIB` に、作成と動作中のサンドボックスのための 2 GiB を足した値）を下回ることを示すので、ディスクの空きを増やしてください（次の項目を参照）。`base_failed` の行にはエラーが入ります。`diskMode` が `copy` のときは、作成のたびにイメージ全体をコピーします。レイヤーを使うには `KUMOBAD_DISK_MODE=copy` を外してください。

## `not enough free disk`（507 `disk_full`）になる

作成、起動つきの作成、`kumoba run` のいずれかが、`KUMOBAD_STATE_DIR` の空き容量を `KUMOBAD_MIN_FREE_DISK_MIB` より少なくするか、イメージのコピーがそもそも入りきりません。kumobad は何もコピーする前に断るので、途中まで書かれたものは残りません。429 と違って時間がたっても解消しないため、TypeScript SDK は再試行できないエラーとして扱います。`kumoba capacity` の `disk.freeBytes` で空き容量を、`disk.stoppedSandboxBytes` で停止中のサンドボックスが使っている容量を確認できます。不要なサンドボックスを削除するか、`kumoba prune-stopped --older-than-ms 86400000 --dry-run` で 1 日以上前に止まったサンドボックスとその容量を確認し、`--dry-run` を外して削除してください。フリート経由では、507 がディスク不足のホストを `diskFullHosts` に示すので、`--host HOST_ID` を付けるとフリート経由でそのホストを prune できます（[ホストのディスクを空ける](/ja/guide/fleet#ホストのディスクを空ける)を参照）。Linux では、状態ディレクトリを reflink に対応したファイルシステム（Btrfs、または `reflink=1` で作った XFS）に置くと、コピーにほとんど容量を使いません。断る前に kumobad 自身に古い停止中サンドボックスを削除させるには、`KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS` を設定してください（[設定](/configuration#daemon-kumobad)を参照）。設定していて 507 になったときは、それらを削除しても空きが足りないと kumobad が判断したということです。削除したものは `GET /v1/events` の `"reason": "disk_pressure"` が付いた `deleted` イベントで確認できます。

## `running sandbox capacity exhausted`（429 `capacity`）になる

`KUMOBAD_MAX_RUNNING` 台のサンドボックスがすでに動いているか、起動中です。起動つきの作成、`kumoba run`、TypeScript SDK の `create()` は、ディスクをコピーする前にすぐ失敗するので、再試行のコストは小さくて済みます。応答には `Retry-After: 5` が付きます。サンドボックスを止めるか削除する、`KUMOBAD_MAX_RUNNING` を増やす（`auto` のときは `KUMOBAD_SANDBOX_MEMORY_MIB`、`KUMOBAD_SANDBOX_CPUS`、`KUMOBAD_RESERVED_MEMORY_MIB` のいずれかを減らす）、または `waitMs`（CLI では `--wait-ms`）で空きを待ってください。使用中の枠の数は `kumoba capacity` で確認できます。`KUMOBAD_ADMIT_BY_MEMORY=1` のときは、新しいサンドボックスの `memoryMib` がメモリ予算の残りに収まらない場合にも同じ 429 になります。使用中のメモリと予算は `kumoba capacity` の `memoryMibInUse` と `memoryMibBudget` で確認できます。メモリを減らして作成する、大きなサンドボックスを止める、または `KUMOBAD_RESERVED_MEMORY_MIB` を減らしてください。

## macOS サンドボックスの起動で `running sandbox capacity exhausted` になる

Apple の制限により、1 台の Mac で同時に動かせる macOS の VM は 2 台までです。UTM や Tart など他のアプリの VM も数に入ります。macOS サンドボックスを 1 つ止めるか、他のアプリの VM を終了してから、もう一度起動してください。詳しくは[サンドボックスで macOS を動かす](/ja/guide/macos#制限)を参照してください。

## kumoba をアップグレードしたら macOS サンドボックスが起動しない

`this macOS sandbox's guest agent is from another kumoba release` は、サンドボックスのディスクにクローン時のエージェントが残っていることを示します。`kumobad macos-image` を実行してください。完成したイメージに対しては、現在のエージェントを入れ直し、それ以外はそのまま残します。それより前に作ったサンドボックスは自分のディスクに古いエージェントを持ち続けるので、必要なものを取り出してから作り直してください。[サンドボックスで macOS を動かす](/ja/guide/macos#イメージを更新する)を参照してください。

## `kumobad macos-image` が途中で止まる

もう一度実行してください。終わった段階は `~/.kumoba/images/macos/build.json` に記録されているので続きから再開し、中断したダウンロードも途中から再開します。`guest provisioning needs macOS 27 or later on the host` と表示された場合は、先に Mac 本体を macOS 27 以降に更新する必要があります。

## それでも解決しない場合

kumobadのログ、`kumoba version`の出力、OSとCPUを添えて[Issue](https://github.com/Parassharmaa/kumoba/issues)を作成してください。セキュリティの問題は公開せずに報告してください。
