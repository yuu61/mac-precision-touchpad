# ドライバー署名方式と運用コストの調査

本リポジトリの 4 ドライバー（`AmtPtpDeviceUsbKm` / `AmtPtpDeviceSpiKm` / `AmtPtpHidFilter` / `AmtPtpBthFilter`）はすべて 64-bit KMDF カーネルモードドライバーである。
パッケージ生成および `signtool` の実行手順自体は [packaging.md](packaging.md#signing) を参照。

要点は次の 3 点に集約される。

1. **テストモード不要化の制約**: レジストリ書き換えや通常の証明書ストア登録だけでは、自己署名カーネルドライバーを通常モードで読み込めない。
    既存環境へ設定変更無しで配布するには **Microsoft 公式署名（Attestation Signing / WHQL）** が必要になる。
2. **費用構造**: Microsoft 側の登録・申請・維持費は **$0（無料）** であり、継続コストは外部認証局（CA）との **EV コード署名証明書契約（$300〜$600 / 年）** のみ。
    一度公式署名を受けたバイナリは証明書期限切れ後も動作し続ける。
3. **組織要件の壁**: EV 証明書と Partner Center 登録は原則として登記された組織を前提としており、個人・OSS プロジェクトでは証明書代以上に **法人格の取得・維持コスト（日本の合同会社で初期約 6〜7 万円〜、維持最低約 7 万円/年〜）** が最大のハードルになる。
    例外として SSL.com が個人事業主向け EV を販売しているが、**個人として Partner Center 登録に成功した公開事例は確認できていない**（[3 章](#個人での登録事例の調査結果)）。

## 1. テストモード無しで動かす手段の比較

### レジストリ書き換えや証明書ストア登録で動かない理由

* **レジストリに解除スイッチがない**: ドライバー署名強制（DSE / KMCI）はブート構成データ（BCD）とカーネル起動時の検証で制御される。
    `HKLM\SYSTEM\CurrentControlSet\Control\CI` 等のキーに DSE を無効化したり自己署名ドライバーを許可したりする設定は存在しない（`bcdedit /set testsigning on` もレジストリではなく BCD ストアを書き換える）。
* **証明書ストアをカーネルが参照しない**: `certlm.msc` の「信頼されたルート証明機関」「信頼された発行元」へ自己署名証明書を追加しても、カーネルは内蔵された信頼ルート（Microsoft WHCP 等）のみを検証に使うため、通常モードではブロックされる。

### 正規手段の比較

| 手段 | テストモード不要 | Secure Boot 維持 | 既存環境へ後付け | 要件・備考 |
| :--- | :---: | :---: | :---: | :--- |
| レジストリ書き換え / 証明書ストア登録 | — | — | — | **不可**（OS 仕様上ブロックされる） |
| **Microsoft 公式署名（Attestation / WHQL）** | 可 | 可 | **可** | EV 証明書（原則法人）と Partner Center 登録が必要 |
| **Custom Kernel Signers (App Control)** | 可 | 可 | **不可**（要クリーンインストール） | Win11 24H2+ / Home 不可 / UEFI への自前鍵登録が必要 |
| **起動時 F7（一時無効化）** | 可 | 状況による | **可** | 再起動ごとに手動操作が必要（次回起動で元に戻る） |

#### App Control for Business「Custom Kernel Signers」の要件と手順
Microsoft 公式の仕組みとして、自前 PKI（自己署名 CA）で署名したカーネルドライバーを Secure Boot 有効・テストモード無しで信頼させる機能があるが、個人 PC 向けには制約が厳しい。

* **対応環境**: Windows 11 24H2 以降（AMD64 は 2026 年 4 月以降の更新、ARM64 は System Guard Secure Launch 対応かつ 2026 年 7 月以降の更新）、**Home 以外のエディション**（Pro / Enterprise / Education）。
* **ファームウェア要件**: UEFI 2.3 以降で Secure Boot 有効かつ、`PK` / `KEK` / `DB` 変数へ自前の鍵を登録できること。
* **導入制約**: **Windows のクリーンインストール（初期セットアップ時）に有効化が必須**であり、稼働中の既存環境には後から適用できない。
* **構築手順の概要**:
  1. 自前の PKI 証明書（ポリシー署名用・ドライバー署名用）を作成する。
  2. UEFI を Setup Mode にして `KEK`（または `PK`）へポリシー署名用の鍵を登録する。
  3. PowerShell（`New-CIPolicy` / `Add-SignerRule -Kernel`）でカスタム署名者を許可する App Control ポリシーを作成する。
  4. Secure Boot 側の鍵に連なる証明書でポリシー自体に署名し、初期セットアップ時に EFI システムパーティションへ配置する。

#### 起動時の一時無効化（F7）
「設定」→「回復」→「PC の起動をカスタマイズする（今すぐ再起動）」→「トラブルシューティング」→「詳細オプション」→「スタートアップ設定」から再起動後に **`F7`（ドライバー署名の強制を無効にする）** を選ぶと、その 1 回の起動セッションのみ署名強制を回避できる。

> [!NOTE]
> 既知の脆弱な署名済みドライバーを悪用してカーネルメモリ上の検証フラグを書き換える手法（BYOVD）やブートローダー改変などの非正規手段も存在するが、OS のセキュリティ境界を破壊する行為であり、メモリ整合性（HVCI）・Windows Defender / EDR・アンチチートに検知／ブロックされるほか、BSOD の原因となるため採用しない。

## 2. Microsoft 公式署名（Attestation Signing / WHQL）の仕組みと費用

### 署名方式と本リポジトリの提出フロー

* **Attestation Signing（構成証明署名）**: Windows 10 / 11 デスクトップ版で通常読み込みさせるための方式。
    HLK テスト環境は不要であり、Windows Update を使わない自前配布（GitHub Releases 等）であれば技術的にはこれで足りる。
  * ただし Microsoft Learn 上の位置づけは「**Attestation signed drivers for testing scenarios**（テスト目的）」であり、2023 年 3 月 1 日以降は一般ユーザー（retail）向けの Windows Update 配信ができない。
    Windows Certified 扱いにもならない。
  * 一方で「Attestation 署名は Windows がそのドライバーを信頼することを示す」とされ、HLK 済み署名との機能上の差はない（Windows 10 / 11 デスクトップでの読み込み可否は同じ）。
  * Windows Server 2016 以降は Attestation 署名のデバイス／フィルタードライバーを受け付けない。
* **WHQL 認定（WHCP）**: Windows Update 経由での一般配信や Windows Server 対応が必要な場合の方式。
    HLK（Hardware Lab Kit）テスト用の実機・サーバー環境が別途必要になる。
* **Azure Artifact Signing（旧 Trusted Signing）の非対応**: 一般アプリ（`.exe` / `.msi`）向けには月額 $9.99〜 のクラウド署名サービスがあるが、カーネルドライバーの Windows Hardware Developer Program 登録・提出要件の代替には使えない。

### Partner Center（Hardware Developer Program）登録の要件と手順

**前提条件（Microsoft Learn 公式手順より）:**

* **EV コード署名証明書**: 登録申請の承認審査に必須。
* **Microsoft Entra ID グローバル管理者アカウント**: 組織テナントがなければ登録途中の「Create work account」で無料作成できる。
* **法的連絡先**: 組織を代表して契約に署名する権限を持ち、Microsoft からの外部メールを受信できる担当者。
    アカウント確認メールへの返信が必要。
* **同意する契約**: Code Signing Agreement / Windows Hardware Compatibility Agreement / Microsoft Marks License Agreement / Windows Analytics Agreement の 4 本。

**登録の流れ:**

1. [Hardware Developer Program 登録ページ](https://partner.microsoft.com/dashboard/account/exp/enrollment/welcome?cloudInstance=Global&accountProgram=hardware) で職場アカウントにサインイン（または新規作成）する。
2. 会社情報を入力するか D-U-N-S 番号で外部企業 DB を検索する。
    該当がなければ「I don't have D-U-N-S number」で手入力する。
3. 法的連絡先を登録し、契約に同意する。
4. 「Manage certificates」で EV 証明書を登録する。
    Partner Center から `Signablefile.bin` をダウンロードし、`signtool` で `/fd sha256` とタイムスタンプ付きで署名してアップロードする。
5. グローバル管理者のメールボックスに届く**事業内容のアンケート**に回答する（未回答の間は登録が進まない）。
6. すべての承認が完了するとグローバル管理者宛てに通知メールが届く。

**証明書の扱い:**

* EV 証明書は「登録のために必要であり、ドライバー自体への署名に使う必要はない」と明記されている。
* 提出する `.cab` は、Partner Center に登録済みであれば **通常の Authenticode（OV 等）証明書でも署名できる**（EV での署名は強く推奨）。
* ただし「**登録済みの EV 証明書が提出時点で有効であること**」も要件のため、継続的に提出する限り EV 証明書の更新は必要になる。
* アカウントに登録できる証明書数に上限はない。
    Azure Artifact Signing（旧 Trusted Signing）は EV の代替として認められていない（Microsoft Q&A での回答）。

**本リポジトリでの提出手順:**
1. `cargo xtask package --arch all --release --sign ...` でパッケージを生成し署名する（[packaging.md](packaging.md#signing)）。
2. [packaging/New-CabinetFile.ps1](../../packaging/New-CabinetFile.ps1) で提出用 `.cab` を作成し、Partner Center に登録済みの証明書（EV 推奨）で `.cab` に署名する。
3. Partner Center（Windows Hardware Developer Program）へ提出し（「Submit new hardware」でテスト署名オプションは外したまま Attestation を選択）、Microsoft 署名済みパッケージを取得する。
    Microsoft は `.sys` に署名を付け直し、`.cat` を再生成して差し替える。

### 費用構造と維持費

Microsoft 側（Partner Center ハードウェアプログラム登録、Entra ID Free アカウント維持、Attestation Signing / WHQL 申請）の費用は **初期・維持・更新すべて $0（無料）** である。
    継続費用は外部 CA との EV 証明書契約のみで発生する。

| 項目 | 費用の目安 | 補足 |
| :--- | :--- | :--- |
| **Microsoft 登録・署名申請料** | **$0（回数無制限）** | Partner Center への提出回数による従量課金なし |
| **EV コード署名証明書（必須）** | **$300〜$600 / 年** | 有効期限上限は最大約 15 ヶ月（460 日）。<br>CA・国内窓口により価格差あり（[4 章](#4-ev-コード署名対応-ca-の比較)参照） |
| **USB トークン / クラウド HSM 費** | **$0〜$150** | FIPS 140-2 Level 2 以上のハードウェア保管が必須。<br>トークン送料やクラウド利用料（証明書代に含むプランあり） |
| **ドライバー更新時の追加署名費** | **$0** | 証明書の有効期間内なら何度ビルド・再提出しても無料（一部クラウド HSM の回数課金プランを除く） |

**更新有無による維持費の違い:**

| 運用パターン | 証明書・Microsoft 側の維持費 | 挙動・備考 |
| :--- | :--- | :--- |
| **一度署名して終わり**<br>（以後ドライバーを更新しない） | **$0** | 一度 Microsoft 署名を受けたドライバーは、自社の EV 証明書が期限切れになってもそのまま動作し続ける。<br>将来再改修したくなった時点で、改めて EV 証明書を購入・Partner Center に再登録すればよい。 |
| **継続的に更新する**<br>（バグ修正・OS 対応を続ける） | **$300〜$600 / 年**<br>（CA の EV 証明書更新費） | 新規 `.cab` を提出するには有効な EV 証明書が必要（約 1 年ごとに更新）。<br>物理 USB トークンは 2 年目以降再利用できる CA が多い。 |

※この目的で法人を新設した場合は、ドライバー更新の有無に関わらず法人維持費（[3 章](#3-申請主体の要件と法人形態の比較)）が毎年固定で発生する。

## 3. 申請主体の要件と法人形態の比較

### 個人事業主での申請ハードルと各 CA の対応状況

日本の個人事業主のまま EV コード署名証明書と Partner Center 登録を通すのは**原則不可、または極めてハードルが高い**。
Microsoft 承認 6 社の中で、**個人事業主向けの EV 専用プランを公式に用意しているのは SSL.com のみ**である。
ただし SSL.com 自身の申請ガイドでも、公的な事業登録・D&B 等の事業リスト掲載が求められており、「登記不要」とする製品ページの宣伝とは食い違う（[後述](#sslcomev-code-signing-for-sole-proprietorsの詳細と注意点)）。

| CA | 未登記の個人事業主向け EV 専用プラン | 公的登録済み個人事業主（商号登記・DBA 等）での EV 申請 | 個人向け下位製品（非 EV） |
| :--- | :---: | :--- | :--- |
| **SSL.com** | **あり（条件付き）**<br>（EV Code Signing for Sole Proprietors: **$359 / 年〜**。<br>申請ガイド上は D&B 等の事業リスト掲載が必要） | 可（公証人 / CPA / 弁護士認証フォーム＋身分証等） | あり（IV Code Signing） |
| **DigiCert** | **なし** | CA/B フォーラム `Business Entity` 枠で規約上は対象になり得るが、政府の事業登録＋公証・法的意見書等が必須（国内窓口では実質法人前提） | あり（個人向け標準 / IV） |
| **Sectigo** | **なし** | 同上（公的登録＋公証人による対面確認フォーム等の追加書類が必要）。<br>韓国の登録済み個人事業主に EV が発行された事例あり（[後述](#個人での登録事例の調査結果)） | あり（Individual Code Signing） |
| **Certum** | **なし** | 政府発行の公的事業登録書類が必須（個人 ID＋公共料金明細だけでは不可） | あり（Open Source / Standard ※**EV ではない**） |
| **GMO GlobalSign** | **なし** | 国内 EV コードサイニングは実質 **法人登記（株式会社・合同会社等）前提** | 個人向け EV なし |
| **IdenTrust** | **なし** | 米国法人・政府機関向け中心で日本からの利用は非現実的 | — |

※Certum の Open Source Code Signing や他社の Individual（IV）/ OV 証明書は **EV ではない** ため、Microsoft Partner Center のカーネルドライバー署名には利用できない。

#### SSL.com「EV Code Signing for Sole Proprietors」の詳細と注意点

法人登記を持たない個人事業主・個人開発者が EV 証明書を取得できるほぼ唯一のルートだが、手続き・審査の両面に注意点がある。

* **販売ページと申請ガイドの食い違い**
  * 製品ページは「登録済み事業体は不要（no registered business entity required）」と宣伝しているが、申請ガイド（[Sole Proprietor EV Application](https://www.ssl.com/guide/sole-proprietor-ev-application/)、2026 年 8 月更新）では「政府機関での存在証明がない個人事業主は EV 要件を満たさない」とした上で、**公証済みの Personal Identification Form に加え、Dun & Bradstreet 等の適格な独立事業リストおよび政府の事業リストへの掲載**を求めている。
    開業届のみ・D-U-N-S なしの状態では通らない可能性が高い。

* **コスト目安**:
  * 証明書本体: **$359 / 年**（定価、リセラー経由で $287〜$310 程度〜、複数年割引あり）
  * 鍵保管費（別途）: 物理 USB トークン（YubiKey FIPS 等）本体・国際送料、または **eSigner（$100 / 年〜）**
  * 日本での第三者認証費（別途）: 公証役場の外国文私署証書認証（**約 11,500〜12,500 円前後**。
    弁護士・公認会計士に依頼する場合は別途数万円）
* **必要書類・手順（英語対応）**:
  1. EV 規定同意書（Subscriber Agreement / Authorization Form）
  2. 顔写真付き公的身分証（パスポート等）＋身分証を顔の横に持ったセルフィー写真＋住所証明（直近の公共料金請求書等）
  3. **EV Sole Proprietor Form（Personal Identity Verification Form）への第三者認証**（公証人・公認会計士・弁護士のいずれかの署名と公印／職印。
    法人登記なしの場合、証明書名義は**個人の本名**になる）
  4. 電話確認（英語コールバック。
    D-U-N-S 等の事業リストがあると審査が通りやすい）
* **最大の注意点（Partner Center 側の関門）**:
  * SSL.com の審査を通過しても、Microsoft Partner Center（Hardware Developer Program）登録には無料の **Microsoft Entra ID（組織テナント・グローバル管理者）** 作成と Microsoft 側の組織審査が必要。
  * 未登記の個人事業主・新規テナントは自動審査（Legal Business Verification / D-U-N-S 照合）で `Pending Partner Action` や `Rejected` になりやすく、Microsoft サポートへの英語チケットでの手動エスカレーションが必要になるリスクがある。
    購入前に SSL.com 側へ「日本在住・日本の公証役場認証で発行可能か」を事前確認するのが安全。

#### 個人での登録事例の調査結果

2026 年 11 月時点で、Microsoft Learn / Microsoft Q&A / Tech Community / GitHub / 国内外ブログを調査したが、**個人・個人事業主として Hardware Developer Program の登録に成功したことを示す公開事例は見つからなかった**。
    一方で、**登録済み個人事業主が EV 証明書を取得したうえで Partner Center の事業審査に落ちた事例**は 1 件確認できた。

* **韓国の登録済み個人事業主の事例（[Microsoft Q&A, 2026 年 8 月](https://learn.microsoft.com/en-us/answers/questions/5966784/business-verification-fails-automated-check-for-a)）**:
  * 2026 年 7 月に事業登録（個人 VAT 納税者）した個人事業主が、D-U-N-S 番号を取得し、**Sectigo の EV 証明書の発行を受けた**うえで Partner Center に「Company」として申請した。
  * メール・本人・雇用の確認は通過したが、**Business Verification が自動審査で失敗**。
    国税庁発行の事業者登録証明書をアップロードして再審査中のまま、ステータスは `Pending Partner Action`／全体で `Rejected` となっていた（D&B の登録内容に合わせて州・地域欄も修正済み）。
  * 回答は AI 生成のもののみで、Microsoft スタッフによる解決は確認できない（AI 回答は「最大 3 回まで異議申し立て可能」としているが未検証）。
  * **示唆**: 登録済み個人事業主であれば CA 側（少なくとも Sectigo）は EV を発行し得るが、Partner Center 側の事業審査が別の関門になる。
    設立直後で D-U-N-S も新しい事業者は自動照合に通りにくい。
* **Microsoft 側の前提**: 公式登録手順は「組織の Entra ID グローバル管理者」「組織を代表して契約に署名できる法的連絡先」「会社情報または D-U-N-S」を前提としている。
    Microsoft Q&A のモデレーター回答でも「登録には company account（Entra ID）が必要」とされている。
    Microsoft Store 向け開発者アカウントには Individual 区分があるが、Hardware プログラムには個人区分がない。
* **Partner Center の事業プロファイル要件**: 公式ドキュメント（[Verify your company profile](https://learn.microsoft.com/en-us/partner-center/account-settings/update-your-partner-profile)）は「個人事業主の場合は事業名（屋号）を法人名として使う」「法人名は正式な事業登録記録と完全一致させる（略記・誤記不可）」としており、**照合先となる公的な事業登録記録がある**ことを前提にしている。
    日本の開業届は登記簿のような公開記録ではないため、照合の根拠になりにくい。
* **CA 側の主張の食い違い**: SSL.com は個人事業主向け EV を「登記不要・Windows Hardware Dev Center 利用可・OSS メンテナー向け」と宣伝しているが、自社の申請ガイドでは公的登録・D&B 掲載を求めている。
    Certum 系リセラーも「**登記済み**の個人事業主は事業体として EV 対象になり得るが、私人は不可」と説明している。
* **企業でも審査・登録で詰まる例がある**: 登録システム障害でサポートチケットが長期間解決しなかった例（2024 年）や、Hardware プログラムが選択できず未解決の例（2026 年 11 月）が報告されている。
    D-U-N-S を持たない個人ではさらに不確実性が高い。
* **最も近い事例**: 6 章の Nefarius 氏（**Nefarius Software Solutions e.U.**）はオーストリアの商業登記簿に登録された個人企業（eingetragenes Einzelunternehmen）であり、法人格はないが「登記された事業体」として運用している。
    日本では商号登記済み個人事業主が近いが、国内 CA・Partner Center 側で同等に扱われるかは未確認。

**可否を確定させる手順（低コスト順）:**

1. SSL.com へ購入前問い合わせ（日本在住・未登記個人での発行可否と、その証明書で Partner Center Hardware プログラムに登録できた顧客実績の有無）。
2. Microsoft Q&A または Partner Center サポートへ「法人格のない個人事業主が Hardware Developer Program に登録できるか」を質問する。
3. 登録画面は無料で途中まで進められるため、会社情報入力時に個人／個人事業主の選択肢があるかを確認する（Entra ID テナントは作成される）。

* **商号登記済みの個人事業主について**: 法務局で商号登記（登録免許税 3 万円・毎年の均等割 0 円）を行えば登記事項証明書を取得できるが、**国内大手 CA の多くは EV 対象を法人格（株式会社・合同会社等）に限定している**ほか、Partner Center 側の照合でも詰まりやすいため、登記前に必ず申請予定 CA へ事前確認が必要。

### 組織形態の比較

日本国内でドライバー署名を目的に組織を持つ場合、**合同会社（GK）が設立費・審査の確実性の両面で最有力**となる。

| 形態 | 設立人数 | 設立コスト目安 | 毎年の固定維持費 | EV / Partner Center 審査 | 評価・備考 |
| :--- | :---: | :--- | :--- | :---: | :--- |
| **合同会社（GK）** | **1 名〜** | **約 6〜7 万円〜**<br>（登録免許税 6 万円＋電子定款） | **最低 約 7 万円 / 年**<br>（法人住民税均等割）＋決算申告 | **◎ スムーズ** | **最有力。**<br>株式会社と審査上の差がなく、1 人・最安クラスで設立可能 |
| **株式会社（KK）** | 1 名〜 | 約 20 万円〜<br>（登録免許税 15 万円＋定款認証） | 最低 約 7 万円 / 年＋決算公告・役員重任登記 | **◎ スムーズ** | 署名目的では合同会社より初期・維持の手間が増えるのみ |
| **一般社団法人** | **2 名以上** | 約 11〜12 万円〜<br>（登録免許税 6 万円＋定款認証） | 原則 約 7 万円 / 年<br>※非営利・収益事業なしで自治体減免の余地あり | **○ やや注意** | 1 人で設立不可。<br>外部 DB（D-U-N-S 等）登録率が低く英語・定款確認が長引きやすい |
| **個人事業主（商号登記）** | 1 名 | 約 3 万円（登録免許税） | **0 円** | **△〜× CA 依存** | 国内大手 CA の多くは法人限定。<br>事前確認なしでの登記は非推奨 |
| **海外法人（米国 LLC 等）** | 1 名〜 | $300〜$1,000 程度（州手数料・代行費込） | $150〜$400 / 年 程度（州・Agent 費） | ○（米国基準） | **日本居住者には非推奨。**<br>日本での外国法人税務・口座・トークン郵送管理が煩雑 |

## 4. EV コード署名対応 CA の比較

### Microsoft 承認済み CA（6 社）の比較

Windows Hardware Developer Program で公式に承認されている EV コード署名 CA は以下の 6 社のみである。

※価格は 1 年契約の目安。
既存 HSM 持ち込み（BYO HSM: CloudHSM / クラウド KMS 等）を選ぶ場合、物理トークン代・国際送料が不要な分、通常版と同額〜やや安くなる。

| CA | 通常価格目安（1 年） | 既存 HSM 持ち込み目安 | 秘密鍵の保管方式 | 日本語対応 | 特徴・向いているケース |
| :--- | :--- | :--- | :--- | :---: | :--- |
| **Certum** | **$250〜$400** | —（SimplySign 標準） | **SimplySign（クラウド）** / USB トークン | 英語 | 最安クラス。<br>SimplySign はスマホ認証（TOTP）＋クラウド保管で物理トークン不要 |
| **Sectigo**<br>（旧 Comodo） | **$300〜$500**<br>（国内代理店: 約 71,500〜78,000 円） | **$260〜$320**<br>（海外リセラー） | USB トークン / 既存 HSM | **国内代理店あり** | コスパと実績のバランスが良い。<br>国内購入時はトークン代・送料別建てか総額確認が必要 |
| **SSL.com** | **$300〜$400**<br>（個人事業主向け EV: $359〜）<br>＋ eSigner（$100/年〜） | **$349**（eSigner 不要） | **eSigner（クラウド HSM）** / USB / 既存 HSM | 英語 | GitHub Actions 等の **CI/CD 自動署名** に強い。<br>eSigner 利用時は署名回数ティア課金あり |
| **GMO GlobalSign** | **89,700 円（税別）**<br>（国内直販・トークン込） | **89,700 円（税別）**<br>（HSM 版同水準） | USB トークン / 既存 HSM | **完全日本語対応**<br>（日本法人） | 日本法人で審査・サポートまで完結し最もスムーズ |
| **DigiCert** | **$600〜$1,000+**<br>（国内代理店: 約 154,000〜171,300 円） | **$696〜$840**<br>（KeyLocker 版より安価） | USB / **KeyLocker** / 既存 HSM | **日本語対応**<br>（国内窓口あり） | 最も高額だが審査が速く、既存クラウド鍵の受け入れ実績も最も広い |
| **IdenTrust** | 米国向け見積り中心 | 要見積り | USB トークン / HSM | 英語（米国中心） | 米国政府・金融機関向け中心で、日本からの導入では通常候補外 |

### 日本国内 CA の実態と国内購入窓口

* **国内資本 CA の対応状況**: Microsoft 承認 6 社のうち、自社発行で対応している日本系 CA は **GMOグローバルサイン 1 社のみ**。
    **サイバートラスト**は DigiCert 製品の国内販売代理であり、**セコムトラストシステムズ**は Microsoft の承認 EV CA リスト対象外。
* **日本語・日本円（請求書払い等）で購入できる主な窓口**:
  * **GMOグローバルサイン**: 直販および国内代理店（約 89,700 円/年・税別）。
  * **Sectigo**: FujiSSL（ニジモ）、ネットディスカバリー、セクティゴジャパン、RMS 等（約 71,500〜78,000 円/年前後・税別、トークン送料の有無要確認）。
  * **DigiCert**: デジサート・ジャパン、サイバートラスト、RMS、日本事務器 等（約 154,000〜171,300 円/年前後・税別）。
* **2025〜2026 年の契約動向**: CA/B フォーラム基準変更により DigiCert や GMOグローバルサイン等で複数年（2〜3 年）契約が廃止され **1 年ごとの契約・審査**が基本となったほか、HSM 要件厳格化・為替影響による価格改定が続いている（GMOグローバルサインは 2026 年 9 月に 78,000 円 → 89,700 円へ改定）。

## 5. CI/CD・クラウド連携構成（GitHub Actions × AWS）

既存の GitHub Actions（[rust-ci.yml](../../.github/workflows/rust-ci.yml)）を CI/CD 基盤とし、**OIDC（`aws-actions/configure-aws-credentials`）** で AWS 側の資格情報や秘密鍵を参照する構成の比較は以下の通り。

### 構成パターンの比較

| 構成パターン | AWS 側に置くもの | AWS 追加費用目安 | GitHub Runner / 署名ツール | 実用度・制約 |
| :--- | :--- | :--- | :--- | :--- |
| **A. AWS Secrets Manager ＋ CA クラウド HSM**<br>（eSigner / KeyLocker 等） | CA クラウド HSM の認証情報<br>（＋Entra ID 資格情報） | **月 $1 未満**<br>（$0.40/Secret/月） | `windows-latest`<br>CA 専用 CLI / KSP（`signtool` 可） | **◎ 最も現実的。**<br>鍵管理を CA 側 HSM に任せ、AWS は資格情報管理・CloudTrail 監査・S3 保管を担当。<br>Partner Center API 自動提出とも繋ぎやすい |
| **B. AWS KMS 直接署名** | **秘密鍵本体**（KMS 非対称鍵）<br>＋ 証明書チェーン | **月 $1 / 鍵**<br>＋ API 従量課金 | `windows-latest`<br>**Jsign**（`--storetype AWS`）等 | **△ CA 対応次第。**<br> AWS KMS は標準の Key Attestation ファイルを出力しないため Sectigo 等で通りにくく、**CA（DigiCert / GlobalSign 等）への事前確認が必須**。<br>また `signtool` 前提の `cargo xtask package --sign` に調整が必要 |
| **C. AWS CloudHSM** | **秘密鍵本体**<br>（シングルテナント専用 HSM） | 常時: **約 $1.81/h**（東京・約 $1,300/月）<br>都度起動: 数ドル/回 | VPC 内 **Self-hosted Runner**（EC2）<br>CloudHSM KSP（`signtool` 可） | **× 大掛かり。**<br> プライベートサブネット配置のためホステッドランナーから直結不可。<br>VPC ランナー構築＋署名時のみの HSM 復元・削除自動化が前提 |

> [!TIP]
> * **AWS Signer / AWS Private CA について**: AWS Signer は Lambda / コンテナ / IoT 向けであり Windows EV 署名には非対応。
    AWS Private CA も Microsoft 承認 CA ではないため公式署名には使えない（Custom Kernel Signers の自前 PKI 用途のみ理論上可能だが月 $400/CA と割高）。
> * **他クラウド KMS の選択肢**: AWS にこだわらず「GitHub Actions から安価なクラウド HSM 鍵を参照する」目的であれば、**Google Cloud KMS（HSM 鍵・月 $1〜$2.5 程度）** や **Azure Key Vault Premium（HSM 鍵・月 $1〜$5 程度）** は CA 向け Key Attestation に標準対応しており、Sectigo や GlobalSign でも標準手順で発行を受けやすい。

### GitHub Actions × AWS 連携のセキュリティ設計原則

1. **OIDC による一時認証**: 静的な `AWS_ACCESS_KEY_ID` 等を GitHub Secrets に置かず、`aws-actions/configure-aws-credentials` で一時クレデンシャルを取得する。
2. **IAM 信頼ポリシーの厳格化**: `sub` 条件を `repo:<owner>/mac-precision-touchpad:environment:release` 等に限定し、通常 CI や PR ビルドからは `kms:Sign` / `secretsmanager:GetSecretValue` を拒否する。
3. **承認ゲートの設置**: GitHub Environments の Required Reviewers を設定し、署名ジョブ実行前に手動承認を必須化する。
4. **監査ログの一元化**: AWS CloudTrail でシークレット取得や `kms:Sign` の実行履歴を記録する。

### Partner Center 提出の自動化（Hardware dashboard API）

Hardware プログラム登録済みアカウントであれば、`.cab` の提出から署名済みパッケージの取得までを REST API で自動化できる。

* **認証**
  * Entra ID アプリを作成して Partner Center アカウントに関連付け（Manager ロール）、Hardware ロールの **Driver Submitter**（必要に応じ Shipping Label owner）を付与する。
    client credentials（`resource=https://manage.devcenter.microsoft.com`）でアクセストークン（有効 60 分）を取得する。
    クライアントシークレットは構成パターン A の Secrets Manager 等で管理する。
* **提出の流れ**（`https://manage.devcenter.microsoft.com/v2.0/my/hardware/...`）:
  1. `POST products` で製品を作成する。
  2. `POST products/{productID}/submissions` で提出を作成し、返却された SAS URI（Azure Blob Storage）へ署名済み `.cab` をアップロードする。
  3. `POST .../submissions/{submissionID}/commit` で提出を確定する。
  4. `GET .../submissions/{submissionID}` で状態をポーリングし、完了後に署名済みパッケージをダウンロードする。
* **実装例**: Microsoft Surface チームの [SDCM（Surface Dev Center Manager）](https://github.com/Microsoft/SDCM) がエンドツーエンドの参考実装として公開されている。

## 6. 他 OSS カーネルドライバーの事例と現実的な選択肢

### 他 OSS プロジェクトの運用パターン

2021 年のクロス署名廃止以降、OSS の Windows カーネルドライバーは次の 4 パターンに分かれている。

1. **メンテナー自身の小規模法人・商業登記企業で維持**
   * **WinFsp**: 作者の法人 **Navimatics LLC** 名義で EV 証明書＋Attestation Signing を運用。
   * **WireGuard / WireGuardNT**: **Edge Security LLC** 名義で EV 証明書＋Microsoft 公式署名を維持。
   * **ViGEmBus / HidHide / BthPS3**: 作者 Nefarius 氏がオーストリアの商業登記個人企業（**Nefarius Software Solutions e.U.**）で EV 証明書を取得し、寄付・スポンサー収入で維持。
2. **企業スポンサー・コミュニティ寄付（Open Collective / GitHub Sponsors）による維持**
   * **Dokany**: EV 証明書期限切れによるリリース停止を経て、寄付およびスポンサー企業（Leosac 等）の支援で署名を維持。
   * **OpenVPN（TAP-Windows / ovpn-dco）**: 商業母体（OpenVPN Inc.）の署名パイプラインを利用。
3. **OSS 無料署名支援（SignPath Foundation）との役割分担**
   * **SignPath Foundation** は OSS 向けに無料の HSM コード署名（GitHub Actions 連携）を提供しているが、**OV レベル限定**のためカーネルドライバーの Attestation Signing には使えない。
    ユーザーモードの `.exe` / `.msi` のみ SignPath で署名し、`.sys` は法人 EV 証明書で別途署名する使い分けが一般的。
4. **テストモード前提への割り切り**
   * 法人維持やスポンサー確保が難しい個人 OSS（開発ビルドや本家 `mac-precision-touchpad` のように個人メンテナー依存で EV 更新がボトルネックになる例）では、テストモード前提とするか、協力法人がついた時点のみ公式署名版を出す形を取っている。

### 本プロジェクトにおける選択肢の整理

| 方針 | 推奨アプローチ | 初期コスト目安 | 年間維持コスト目安 |
| :--- | :--- | :--- | :--- |
| **自前で公式署名版を継続配布する（確実重視）** | 合同会社（GK）設立 ＋ GMOグローバルサイン / Sectigo / SSL.com<br>（＋GitHub Sponsors 等で維持費補助） | 法人設立 約 6〜7 万円<br>＋初年度 EV $300〜$600（国内円建て: 約 71,500〜89,700 円） | 法人均等割 約 7 万円〜<br>＋EV 更新 $300〜$600（国内円建て: 約 71,500〜89,700 円） |
| **法人なしで公式署名に挑戦する（英語・審査リスク許容）** | SSL.com EV Sole Proprietor ＋ 日本の公証役場認証 ＋ Partner Center 登録 | EV $359〜 ＋ トークン/eSigner<br>＋公証 約 11,500〜12,500 円 | EV 更新 $359〜<br>（更新しないなら **$0**） |
| **自前で 1 回だけ公式署名版を出す** | 既存法人（または新設法人）で EV 1 年契約 → Attestation Signing 取得後に証明書更新停止 | EV 1 年分 $300〜$600（国内円建て: 約 71,500〜89,700 円）<br>（既存法人がある場合） | 証明書維持 **$0**<br>（署名済みバイナリは継続動作） |
| **法人設立コストを避けて配布する** | 既存の法人・スポンサー企業に Partner Center 提出を委託・協力依頼 | 交渉次第 | 交渉次第 |
| **個人利用・開発検証に絞る** | テストモード（`bcdedit /set testsigning on`）または条件を満たす環境で Custom Kernel Signers | **$0** | **$0** |

## 参考リンク

* [Custom kernel signers for App Control for Business | Microsoft Learn](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/app-control-for-business/design/custom-kernel-signers)
* [Register for the Microsoft Windows Hardware Developer Program | Microsoft Learn](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/register-for-the-hardware-program)
* [Driver Code Signing Requirements | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-reqs)
* [Driver signing options and best practices | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/driver-signing-offerings)
* [Attestation sign Windows drivers | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-attestation)
* [Manage code signing certificates | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/code-signing-cert-manage)
* [Hardware dashboard API | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/dashboard-api)
* [Hardware Program Verification using Azure's Trusted Signing | Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/5866910/hardware-program-verification-using-azures-trusted)
* [Process to submit files for signing | Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/5903879/process-to-submit-files-for-signing)
* [Sole Proprietor EV Code Signing | SSL.com](https://www.ssl.com/products/software-integrity/code-signing/ev-sole-proprietor/)
* [Sole Proprietor EV Application | SSL.com](https://www.ssl.com/guide/sole-proprietor-ev-application/)
* [Verify your company profile | Partner Center](https://learn.microsoft.com/en-us/partner-center/account-settings/update-your-partner-profile)
* [Business Verification fails automated check for a newly registered sole proprietorship | Microsoft Q&A](https://learn.microsoft.com/en-us/answers/questions/5966784/business-verification-fails-automated-check-for-a)
