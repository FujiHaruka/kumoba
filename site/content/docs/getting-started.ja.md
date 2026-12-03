---
title: はじめに
---

> [!WARNING]
> **アルファ版です。** HTTP API、CLI、SDK、イメージ形式はリリース間で変わる可能性があり、プロトコルのバージョンが変わったときはゲストイメージを入れ替える必要があります。依存する用途ではバージョンを固定してください(`KUMOBA_VERSION=@version@`)。

このページでは、kumobaをインストールし、新しいVMでコードを実行し、サンドボックスを残して作業し、そのデスクトップをブラウザで開くところまでを説明します。

## 始める前に

kumobaにはハードウェア仮想化が必要です。Apple silicon Mac、またはKVMが使えるLinuxを用意してください。

| ホスト | 必要なもの |
| --- | --- |
| macOS 14以降(Apple silicon) | Homebrew |
| Linux(x86_64またはarm64、glibc 2.28以降。RHEL 8、Ubuntu 20.04以降) | `/dev/kvm`への書き込み権限と`zstd` |
| 共通 | `default`イメージ用に約2GBの空きディスク容量 |

1. macOSの場合は、libkrunをインストールします:

   ```sh
   brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd
   ```

2. Linuxの場合は、`zstd`をインストールし、自分のユーザーを`kvm`グループに追加してから再ログインします:

   ```sh
   sudo apt install -y zstd
   sudo usermod -aG kvm "$USER"
   ```

   クラウドのVMでは、ネストされた仮想化に対応したインスタンスタイプか、ベアメタルのインスタンスを選んでください。

コードを動かすマシンにどちらもない場合は、条件を満たす別のマシンでkumobadを動かし、[TLSで接続](/ja/guide/remote-daemon)します。

## 1. インストールする

kumobaをインストールし、`PATH`に追加します:

```sh
curl -fsSL https://kumoba.dev/install.sh | bash
export PATH="$HOME/.kumoba/bin:$PATH"     # シェルのプロファイルにも追記してください
```

`kumobad`デーモン、`kumoba` CLI、`kumoba-worker`、`default`イメージ(Python、Node、Chromium、xfceデスクトップ入りのDebian)が`~/.kumoba`に入ります。ダウンロードしたファイルはすべてリリースの`SHA256SUMS`で検証されます。

## 2. デーモンを起動する

ターミナルを1つ開き、次のコマンドを実行したままにします。設定は不要です:

```sh
kumobad
```

`kumobad`は`~/.kumoba/images`のイメージを読み込み、`~/.kumoba/token`にトークンを作り、`~/.kumoba/kumobad.sock`と`127.0.0.1:7788`でAPIを、`127.0.0.1:7789`でブラウザ用のリンクを提供します。止めるときはCtrl-Cを押すか、別のターミナルで`pkill -x kumobad`を実行します。どちらでもサンドボックスをきちんと止めてから終了します。ターミナルを閉じただけでは`kumobad`もサンドボックスも止まりません。

## 3. VMでコードを実行する

別のターミナルで実行します:

```sh
kumoba run -- python3 -c 'import platform; print(platform.platform())'
```

`kumoba run`は新しいサンドボックスを起動してコマンドを1つ実行し、出力を表示してから削除します。

サンドボックスを残して作業を続ける場合は、次のようにします:

```sh
id=$(kumoba create --image default -q)
kumoba start "$id" -q
kumoba exec "$id" -- pip install requests
echo 'print("hi")' | kumoba write-file "$id" --path /workspace/hi.py
kumoba exec "$id" --cwd /workspace -- python3 hi.py
kumoba shell "$id"                           # サンドボックス内のターミナル。exitで終了します
```

## 4. デスクトップをブラウザで開く

```sh
kumoba desktop "$id" --user kumoba --open
```

ブラウザでサンドボックスのxfceデスクトップが開き、キーボードとマウスで操作できます。**Applications → Terminal Emulator**から、サンドボックス内のシェルを使えます。

終わったらサンドボックスを削除します:

```sh
kumoba delete "$id"
```

## うまくいったときの表示

- `kumoba --version`は`kumoba @version@`と表示します。
- `kumobad`はイベントごとにJSONを1行ずつターミナルに出力します。`"event":"ready"`の行が出れば、リクエストを受け付けています。
- `kumoba run`は、Macで実行してもサンドボックス自身のLinuxカーネルの情報を表示します。たとえば`Linux-6.12.109-aarch64-with-glibc2.41`です。カーネルのバージョンはlibkrunfwによって変わります。
- `kumoba create -q`は新しいサンドボックスのIDを表示します。後のコマンドはこのIDを使います。
- `kumoba desktop --open`はブラウザでサンドボックスのxfceデスクトップを開きます。

## 5. コードから使う

```sh
npm install kumoba
```

```ts
import { Kumoba } from "kumoba";

const kumoba = new Kumoba();

const once = await kumoba.run("python3 --version");
console.log(once.stdout);

const sandbox = await kumoba.create({ user: "kumoba" });
await sandbox.files.write("/workspace/a.txt", "hello");
console.log((await sandbox.run("cat /workspace/a.txt")).stdout);
await sandbox.delete();
```

`new Kumoba()`は`~/.kumoba`のソケットとトークンを自動で見つけます。[Rustライブラリ(英語)](/rust)と[HTTP API(英語)](/http-api)もあります。

## うまくいかないとき

| 表示 | 対処 |
| --- | --- |
| インストーラーがlibkrunが見つからないと表示する(macOS) | [始める前に](#始める前に)の手順でHomebrewからインストールし、インストーラーをもう一度実行します。[トラブルシューティング](/ja/troubleshooting#インストーラーがlibkrunが見つからないと表示するmacos)も参照してください。 |
| `/dev/kvm`に書き込めない(Linux) | 自分のユーザーを`kvm`グループに追加して再ログインします。[トラブルシューティング](/ja/troubleshooting#devkvmに書き込めないlinux)も参照してください。 |
| `kumoba: Cannot reach kumobad` | kumobadが動いていません。別のターミナルで`kumobad`を起動します。[トラブルシューティング](/ja/troubleshooting#kumoba-cannot-reach-kumobadと表示される)も参照してください。 |

ほかのエラーは[トラブルシューティング](/ja/troubleshooting)で説明しています。

## 次のステップ

- [kumobaの仕組み](/ja/architecture)の概要
- [コードを1回だけ実行する](/ja/guide/run-code)
- [デスクトップのライブビューを開く](/ja/guide/desktop)
- [よくある質問](/ja/faq)
- コマンドの一覧は`kumoba`を引数なしで実行すると表示されます。詳しくは[CLIリファレンス(英語)](/cli)を参照してください。
