---
layout: home
title: kumoba
titleTemplate: AIエージェントのための高速サンドボックス
description: AIエージェントのための高速サンドボックスです。1秒未満で起動する本物のVMを、ノートPCでも、サーバーでも、クラウドでも動かせます。

home:
  badge: アルファ版
  title: AIエージェントのための高速サンドボックス
  tagline: 1秒未満で起動する本物のVMです。ノートPCでも、サーバーでも、クラウドでも動きます。
  actions:
    - text: はじめに
      link: /ja/getting-started
      brand: true
    - text: CLI(英語)
      link: /cli
    - text: GitHub
      link: https://github.com/Parassharmaa/kumoba
  terminal: kumobaをインストールし、デーモンを起動し、サンドボックスでコードを実行してデスクトップを開くターミナル
  featuresTitle: kumobaの特長
  features:
    - title: 高速
      details: 作成、起動、実行、削除までが約0.5秒です。
    - title: 本物のVM
      details: サンドボックスごとに独自のカーネルを持ちます。
    - title: エージェント向け
      details: CLIとSDKのすべてのコマンドにJSON Schemaがあります。
    - title: 安全なデフォルト
      details: 通信先の許可リスト、見えないシークレット、すべての接続の記録。
    - title: ライブデスクトップ
      details: kumoba独自のビューアで、ブラウザからサンドボックスのデスクトップを見て操作できます。LinuxとmacOSのどちらのサンドボックスでも使えます。
    - title: どこでも動く
      details: ノートPC、サーバー、クラウド。Apache-2.0です。
  codeTitle: コードから使う
  quickstartTitle: クイックスタート
---

<HomePage>
<template #code-text>

`npm install kumoba`でSDKをインストールします。`new Kumoba()`はデーモンを自動で見つけ、`run`はゲストの終了コード、標準出力、標準エラー出力を返します。

詳しくは[TypeScript SDK](/typescript)、[Rust](/rust)、[HTTP API](/http-api)のリファレンス(英語)を参照してください。

</template>
<template #code>

<<< @/snippets/sdk.ts

</template>
<template #quickstart>

<<< @/snippets/quickstart.sh

macOSでは先にlibkrunをインストールしてください: `brew tap slp/krun && brew install slp/krun/libkrun slp/krun/libkrunfw zstd`。続きは[はじめに](/ja/getting-started)で説明しています。

</template>
</HomePage>
