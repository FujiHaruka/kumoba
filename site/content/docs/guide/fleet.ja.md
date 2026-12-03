---
title: 複数のホストをフリートで動かす
---

1つのkumobadが動かせるサンドボックスは、1台のマシンに収まる数までです。それ以上が必要なとき、またはアプリケーションが`/dev/kvm`のない環境で動くときは、複数のマシンでkumobadを動かし、その前に`kumobad fleet`を置きます。フリートはkumobadと同じHTTP APIを提供するので、CLIとSDKはURLを変えるだけで使えます。新しいサンドボックスごとにホストを選び、ホストが満杯なら次のホストを試し、以後の呼び出しとプレビューはそのサンドボックスを動かすホストへ転送します。

```
アプリ ──(kumobad API)──> kumobad fleet ──TLS、クライアント証明書、トークン──> 各ホストのAPI (7788)
ブラウザ ──(プレビュー)──> kumobad fleet ──TLS、プレビュートークンのみ─────> 各ホストのプレビュー (7789)
```

フリートはサンドボックスの一覧を持ちません。サンドボックスIDにホストが含まれているので、複数のフリートのプロセスが互いに連絡せずに同じホストを使えます。状態はホストファイルだけです。

## 各ホストを準備する

各マシンで`kumobad host init`を実行すると、kumobadがフリートに応える設定になります。ホストのTLS証明書とクライアント証明書用のCAを作り、ネットワークのリスナーを有効にして、ペアリングコードを表示します。詳しくは[フリート用にホストを準備する](/ja/guide/remote-daemon#フリート用にホストを準備する)を参照してください。[別のマシンでサンドボックスを動かす](/ja/guide/remote-daemon)のようにTLSを自分で設定し、下のようにURLとトークンでホストを追加することもできます。配置に使うラベルを各ホストに付けることもできます:

```sh
KUMOBAD_HOST_LABELS=zone=a,gpu=none kumobad
```

フリートと同じマシンのkumobadも、Unixソケットでホストにできます。1台のマシンだけのフリートも作れます。

ホストのkumobaのバージョンは、フリートと同じか1つ前である必要があります(0.10のフリートなら0.10.xと0.9.x)。さらに`GET /v1/info`のあるリリースが必要です。それ以外のホストは、受け付けるバージョンを示して拒否されます。

## ホストを追加する

フリートのマシンで、各ホストが表示したペアリングコードでホストを追加します:

```sh
kumobad fleet add kfp1.eyJ1cmwiOiJodHRwczovLz... --label rack=r1
```

フリートはコードのURLに接続し、コードにあるSHA-256フィンガープリントの証明書だけを受け入れて、コードの1回限りのトークンと証明書署名要求を送ります。ホストはフリート用のクライアント証明書に署名し、ベアラートークンと一緒に返します。フリートはそれらと、自分で作ったクライアント鍵、固定したフィンガープリントを保存し、以後は相互TLSで接続します。コードは1回だけ、約1時間有効です。新しいコードはホストで`kumobad host pair-code`を実行すると表示されます。NATの先などコードと別のアドレスでホストに届くときは、`--url https://...:7788`(と`--preview-url`)を加えます。コードを使うときのURLは`https://`である必要があります。フィンガープリントはTLSでしか確認できないためです。`--name`はクライアント証明書の名前です(既定は`kumobad-fleet`)。出力にクライアント証明書の有効期限(ペアリングから1年)が表示されます。その前に、またはフリートの認証情報を入れ替えるときは、新しいコードでペアリングし直します:

```sh
kumobad fleet repair HOST_ID kfp1.eyJ1cmwiOiJodHRwczovLz...
```

`repair`はそのホストのフリートの証明書、鍵、トークンを置き換え、ラベルは残します。別のホストのコードは拒否します。URLは`--url`、なければ新しいコードから、プレビューURLは`--preview-url`、なければ新しいコード、それもなければ保存済みの値から取ります。

引数で渡したコードは、コマンドの実行中に`ps`でほかのローカルユーザーから読めます。シェルの履歴にも残ります。フリートを操作するスクリプトやツールでは、代わりに`--code-file FILE`で渡すか、`--code-file -`で標準入力から渡してください。どちらのコマンドでも使え、ほかのオプションは同じです:

```sh
printf '%s\n' "$CODE" | kumobad fleet add --code-file - --label rack=r1
kumobad fleet repair HOST_ID --code-file /run/secrets/pair-code
```

BOMと前後の空白、改行は無視されます。ファイルの中身がペアリングコードでないとき、または64 KiBより大きいときは、何も使わず、何も書き込まずに拒否されます。`--code-file`とコードの引数を両方指定することはできません。

フリートはコードを使う前に、確認できることを確認します。URLとプレビューURL、そしてコードのフィンガープリントがフリートにあるホストのものかどうかです(そうなら`add`は`repair`を案内し、コードは使われません)。ホストの応答が必要な確認(バージョンや、ホストが返す`hostId`)はペアリングの後でしか失敗できません。そのときのエラーは、ホストが発行したクライアント証明書(CNとシリアル番号)を示します。その証明書は期限が切れるか、ホストで`kumobad host init --force`がクライアントCAを置き換えるまで有効です。

認証情報を自分でコピーしたホストを追加するときは、APIのURLとトークンを指定します。証明書は、そのCA(`--ca`)かSHA-256フィンガープリント(`--fingerprint`)で信頼します。ホストがクライアント証明書を求めるときは`--cert`と`--key`で渡します:

```sh
kumobad fleet add --url https://host-a.example.com:7788 \
  --preview-url https://host-a.example.com:7789 \
  --token-file host-a.token --ca host-ca.pem \
  --cert fleet.pem --key fleet.key --label rack=r1
kumobad fleet add --url unix:///home/me/.kumoba/kumobad.sock \
  --token-file ~/.kumoba/token
```

どちらの場合も、`fleet add`はまずホストの`/v1/info`を読み、バージョンを確認してから、ホストが返す`hostId`で保存します。同じIDのホストがすでにあれば拒否します。あるマシンの状態ディレクトリを別のマシンにコピーしたとき(VMやマシンイメージの複製)に起こります。コピー先の`KUMOBAD_STATE_DIR`にある`host-id`を消して再起動してください。`--label`のラベルはホスト自身のラベルとまとめられ、同じキーではフリートの値が優先されます。

ホストファイルは`~/.kumoba/fleet/hosts.json`(`KUMOBA_FLEET_HOSTS`)です。中のトークン、クライアント鍵、証明書は、`~/.kumoba/fleet/key`(`KUMOBA_FLEET_KEY_FILE`、初回に作成、モード0600)の鍵でChaCha20-Poly1305により暗号化されます。この鍵はホストファイルのバックアップに含めないでください。別のボリュームのファイルやシークレットストアのファイルを`KUMOBA_FLEET_KEY_FILE`に指定することもできます。ホストファイルだけでは認証情報は読めません。各ホストの認証情報はそのエントリにも結び付けられています。`url`、`previewUrl`、ラベルを手で書き換えると読めなくなるので、ファイルを編集してもホストのトークンを別の宛先に送らせることはできません(ホストの移動には`kumobad fleet repair`を使います)。鍵を失うと保存したホストは使えません。ホストファイルがあって鍵がないとき、フリートは新しい鍵を作らずに起動を拒否します。鍵を戻すか、ホストを追加し直してください。他のユーザーが鍵を読めるときは`fleet_key_readable`をログに出します。

## フリートを起動する

```sh
kumobad fleet
```

何も設定しなければ、`~/.kumoba/fleet.sock`と、APIは`127.0.0.1:7798`、プレビューは`127.0.0.1:7799`で待ち受けます。ローカルのkumobadと並べて動かせます。設定はkumobadと同じで、`KUMOBAD_`の代わりに`KUMOBA_FLEET_`を使います: `KUMOBA_FLEET_SOCKET`、`KUMOBA_FLEET_LISTEN`、`KUMOBA_FLEET_PREVIEW_LISTEN`、`KUMOBA_FLEET_PREVIEW_URL`、`KUMOBA_FLEET_TLS_CERT`、`KUMOBA_FLEET_TLS_KEY`、`KUMOBA_FLEET_TLS_CLIENT_CA`。ループバック以外のアドレスにはTLSが必要です。フリート自身のトークンは`~/.kumoba/fleet/token`(`KUMOBA_FLEET_TOKEN_FILE`)で、ホストのトークンとは別です。`SIGHUP`でトークンとTLSのファイルを読み直します。

クライアントをフリートに向けます:

```sh
export KUMOBA_URL=unix://$HOME/.kumoba/fleet.sock
export KUMOBA_TOKEN_FILE=~/.kumoba/fleet/token
kumoba create --image default --start
```

`kumobad fleet add`と`remove`はホストファイルを書き換えます。動いているフリートは、次のヘルスチェックで再起動なしに変更を取り込みます。

## サンドボックスの配置

`"start": true`の作成と`POST /v1/run`は、次の条件を満たすホストに送られます:

- 直近のヘルスチェックに応え、ドレイン中でなく、フリートが受け付けるバージョンで動いている
- そのイメージを持っている
- リクエストの`placement`のラベル(`"placement": {"zone": "a"}`など)をすべて持っている

その中で、空いている実行スロットが最も多いホストを選びます。ただし、空きディスクが`KUMOBAD_MIN_FREE_DISK_MIB`を上回ると報告しているホストを先に試すので、pruneが必要になるホストは最後になります。そのホストがその間に満杯になって429を返すか、ディスクが足りずに507 `disk_full`を返すと、フリートはすぐ次のホストを試します。試したホストがすべてディスク不足なら、`waitMs`があってもすぐに507 `disk_full`を返し、それらのホストを`diskFullHosts`に示します(応答しなかったホストがあるときは503 `host_unavailable`)。[ホストのディスクを空ける](#ホストのディスクを空ける)を参照してください。すべて満杯なら`Retry-After: 5`付きの429 `capacity`を返します。`waitMs`があれば、その時間まで250 msごとに試します(条件に合うホストが1つだけなら`waitMs`をそのホストに渡し、待っているリクエストは順番に処理されます)。`start`のない作成は、空きスロットが最も多いホストに送られます。macOSイメージでは、`/v1/info`のイメージの`kind`をもとに、macOSスロットがすべて埋まったホストを除き、残りを空いているmacOSスロットの数で並べます。1つ前のバージョンのホストは`kind`を返さないので、実行スロットの数で並べ、そのホスト自身の429で次へ進みます。`KUMOBAD_ADMIT_BY_MEMORY=1`のホストはメモリ予算を報告し、フリートはLinuxイメージのときにそれを使います。予算全体がサンドボックスの`memoryMib`(指定がなければ4096)より小さいホストを除き、残りを「空きスロット数」と「空きメモリに入るそのサイズのサンドボックスの数」の小さいほうで並べるので、メモリが埋まったホストを先に試すことはありません。予算が埋まったホストは429、サンドボックスに対して小さすぎるホストは422 `exceeds_host_memory`を返し、どちらの場合もフリートは次のホストへ進みます。どのホストの予算にも収まらないときは、`waitMs`があってもすぐに422 `exceeds_host_memory`を返します。

## ヘルスチェック、ドレイン、バージョン

フリートは2秒ごと(`KUMOBA_FLEET_POLL_MS`)に各ホストの`/healthz`、`/v1/capacity`、`/v1/info`を確認します。3回続けて失敗すると(`KUMOBA_FLEET_UNHEALTHY_AFTER`)、そのホストには新しいサンドボックスが送られず、そのサンドボックスへの呼び出しは、ホストが再び応えるまで503 `host_unavailable`を返します。チェックの合間に応えなくなったホストへの呼び出しも、すぐに同じ応答を返します。ホストの状態が変わるたびに`fleet_host`をログに出します。

アップグレードや退役のためにホストを外すには:

```sh
kumobad fleet drain HOST_ID        # --strictで停止中のサンドボックスの起動も拒否
kumobad fleet undrain HOST_ID
```

これはホスト自体をドレインするので、このフリートだけでなくすべてのクライアントからの新しいサンドボックスを拒否します。動いているサンドボックスはそのまま続きます。ローリングアップグレードでは、ホストをドレインし、`kumobad fleet list`で実行数が0になるのを待ち、アップグレードして再起動し(先に確認したいときは`KUMOBAD_DRAIN_ON_START=1`)、ドレインを解除します。

`kumobad fleet list`は各ホストの状態(`active`、`draining`、`unhealthy`、`refused`)、バージョン、ラベル、イメージ、容量、最後のエラーをJSONで出します。動いているフリートの`GET /v1/fleet/hosts`も同じ内容を返します。`kumobad fleet check`はホストごとに1行出し、使えないホストがあれば終了コード1で終わります:

```
d371e8385e751d26 https://host-a.example.com:7788: active tls version=0.10.0 guest=3 hypervisor=yes images=default running=1/4
345f7ed97ec0b278 https://host-b.example.com:7788: FAIL unhealthy (host 345f7ed97ec0b278 is unavailable: connecting timed out)
```

## サンドボックスを別のホストへ移す

停止中のサンドボックスは、それを作ったホストにあります。1つを移すときや、ドレインしたホストを空にするときは:

```sh
kumobad fleet move HOST_A.SANDBOX_ID HOST_B   # HOST_Bを省くと、空きディスクが最も多いactiveなホストへ
kumobad fleet drain HOST_A --move-stopped     # ドレインしてから、停止中のサンドボックスをすべて移す
```

どちらも、サンドボックスを元のホストからエクスポートし、アーキテクチャとゲストプロトコルが同じ別のactiveなホストにインポートしてから、元を削除します。サンドボックスごとに新しいIDを含む`{"from": "...", "to": "..."}`の行を出します。ホストを指定しないときはディスクに空きのあるホストから選び、ドレインでは、空きのあるホストのうちそれまでに受け取ったバイト数が最も少ないホストへ送って、移動先を分散します。インポートを断ったホスト(ディスク不足、ドレイン中、ディスクがイメージより大きい)があれば、次のホストへ回します。

- 移したサンドボックスは、元のホストでイメージとほとんど共有していたとしても、新しいホストでディスク全体の容量を使います。多くの移動を受けるホストには、それだけの空きが必要です。
- 元は、エクスポートしたときと同じく停止したままのときだけ削除します。その間に起動されていたら元は残り、コピーを削除し、その行に`error`が入ります。もう一度移してください。
- 失敗したサンドボックスは元の場所に残り、その行に`error`が入ります。そのとき`drain --move-stopped`は終了コード1で終わります。インポートの応答が失われた場合、元が残ったまま新しいホストにコピーができていることがあります。同じコマンドをもう一度実行すると、`movedFrom`のキーでそのコピーを見つけ、コピーし直さずに移動を終えます。
- シークレットは移りません。新しいホストで設定し直してください。動いているサンドボックスは移しません。止めるか止まるのを待ってから、もう一度実行してください。止まっているホストからはエクスポートできないので、ホストが応えるうちに移してください。

フリートのAPIでは、`GET /v1/sandboxes/{id}/export`はサンドボックスのホストに届き、`POST /v1/sandboxes/import?host=HOST_ID`はアーカイブをそのホストへ送ります。`host`を省くと、空きディスクが最も多いactiveなホストへ送ります。

`/v1/info`が追加時と違う`hostId`を返すホストは`refused`になり、そのIDへの呼び出しは`host_unavailable`を返します。そのアドレスのマシンが、フリートの知っているマシンではなくなったためです。削除して追加し直してください。

## ホストのディスクを空ける

条件に合うホストがすべてディスク不足で作成を断ると、フリートは507 `disk_full`を返し、それらのホストのIDを`diskFullHosts`に示します。フリート経由でそのホストの古い停止中サンドボックスを削除(prune)してから、もう一度作成してください。`KUMOBAD_PRUNE_STOPPED_ON_DISK_PRESSURE_MS`を設定したホストはこれを自分で行います。作成が収まるまで自分の古い停止中サンドボックスを削除し、それでも空きが足りないときだけ507を返します([設定](/configuration#daemon-kumobad)を参照)。`KUMOBA_URL`をフリートに向けて:

```sh
kumoba prune-stopped --older-than-ms 86400000 --host HOST_ID --dry-run   # 削除されるものを一覧する
kumoba prune-stopped --older-than-ms 86400000 --host HOST_ID             # 削除する
kumoba prune-stopped --older-than-ms 86400000                            # すべてのホスト
```

フリートは各ホスト自身のpruneを実行するので、ホスト単体と同じ安全性が保たれます。実行中、起動中、別の呼び出しで使用中のサンドボックスと、まだ応答していない作成には手を付けず、`--older-than-ms`以上前に停止したものだけを削除し、`--dry-run`では何も削除しません。応答には削除したものがフリートのIDで並び、`hosts`にホストごとの解放バイト数、`failedHosts`にpruneしなかったホストとその理由が入ります。`"mayHavePruned": true`のホストはリクエストを受け取ったものの、応答が失われたか、すべてのホストをpruneするときに30秒を超えたので、一部のサンドボックスが消えているかもしれません。どれが消えたかは`GET /v1/events`の`deleted`イベントで分かり、`--host`でそのホストだけをpruneすれば応答を最後まで待ちます。どこかのホストでpruneできれば200、どのホストでもできなければ503 `host_unavailable`を返します。もう一度実行しても安全です。TypeScriptでは`kumoba.pruneStopped({ olderThanMs, host })`です。

## メトリクス

フリートの`GET /metrics`は、フリートのトークンで呼ぶと、activeかdrainingの各ホスト自身のメトリクスに`host`ラベルをつけて返し、各ホストの状態、ドレイン、実行枠も加えます。フリートにPrometheusのジョブを1つ向ければ、ホストをまたいで容量、起動時間、拒否をグラフにできます:

```yaml
scrape_configs:
  - job_name: kumobad-fleet
    authorization:
      credentials_file: /etc/prometheus/kumobad-fleet.token
    static_configs:
      - targets: ["127.0.0.1:7798"]
```

フリートが読めなかったホストや、正しいPrometheusのテキスト形式で応えなかったホストは`kumobad_fleet_host_metrics_up`が0になります。ホストが落ちているのか、応答がおかしいだけなのかは`kumobad_fleet_host_state`でわかります。各系列は[メトリクス](/http-api#metrics)(英語)を参照してください。

## 1つのkumobadとの違い

フリートはkumobadのAPIに次の違いを加えて応えます。詳しくは[HTTP API](/http-api#fleet)を参照してください。

- サンドボックスIDは`<hostId>.<sandboxId>`です。
- プレビューのパスは`/v1/preview/<hostId>/<token>/...`です。`expose`と`desktop`のリンクはフリートのプレビューリスナーを指し、フリートがWebSocketも含めてホストへ転送します。
- `GET /v1/capacity`はホストの合計と、`hosts`にホストごとの値を返します。`GET /v1/sandboxes`、`GET /v1/events`、`GET /v1/access-log`はすべてのホストをまとめ、応えなかったホストを`unavailableHosts`に示します。イベントフィードとアクセスログはホストごとに、各ホストの記録順で返され、1つのカーソルが全ホストの位置を持ちます。
- `POST /v1/sandboxes/prune-stopped`は`host`で1つのホストだけをpruneします。省くとすべてのホストでpruneし、pruneしなかったホストを`failedHosts`に示します。
- `GET /v1/info`、`POST /v1/drain`、`DELETE /v1/drain`は400を返します。ホストは`GET /v1/fleet/hosts`で読み、`kumobad fleet drain`でドレインします。
