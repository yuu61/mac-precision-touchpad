# ドライバー署名方式と運用コストの調査

本リポジトリの 4 ドライバー（`AmtPtpDeviceUsbKm` / `AmtPtpDeviceSpiKm` / `AmtPtpHidFilter` / `AmtPtpBthFilter`）はすべて 64-bit KMDF カーネルモードドライバーである。パッケージ生成および `signtool` の実行手順自体は [packaging.md](packaging.md#signing) を参照。

要点は次の 3 点に集約される。

1. **テストモード不要化の制約**: レジストリ書き換えや通常の証明書ストア登録だけでは、自己署名カーネルドライバーを通常モードで読み込めない。既存環境へ設定変更無しで配布するには **Microsoft 公式署名（Attestation Signing / WHQL）** が必要になる。
2. **費用構造**: Microsoft 側の登録・申請・維持費は **$0（無料）** であり、継続コストは外部認証局（CA）との **EV コード署名証明書契約（$300〜$600 / 年）** のみ。一度公式署名を受けたバイナリは証明書期限切れ後も動作し続ける。
3. **組織要件の壁**: EV 証明書は原則として登記された法人が必要であり、個人・OSS プロジェクトでは証明書代以上に **法人格の取得・維持コスト（日本の合同会社で初期約 6〜7 万円〜、維持最低約 7 万円/年〜）** が最大のハードルになる。

## 1. テストモード無しで動かす手段の比較

### レジストリ書き換えや証明書ストア登録で動かない理由

* **レジストリに解除スイッチがない**: ドライバー署名強制（DSE / KMCI）はブート構成データ（BCD）とカーネル起動時の検証で制御される。`HKLM\SYSTEM\CurrentControlSet\Control\CI` 等のキーに DSE を無効化したり自己署名ドライバーを許可したりする設定は存在しない（`bcdedit /set testsigning on` もレジストリではなく BCD ストアを書き換える）。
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

* **Attestation Signing（構成証明署名）**: Windows 10 / 11 クライアント向けに通常読み込みさせるための方式。HLK テスト環境は不要であり、通常の配布ではこれで足りる。
* **WHQL 認定**: Windows Update 経由での配信や Windows Server 対応が必要な場合の方式。HLK（Hardware Lab Kit）テスト用の実機・サーバー環境が別途必要になる。
* **Azure Artifact Signing（旧 Trusted Signing）の非対応**: 一般アプリ（`.exe` / `.msi`）向けには月額 $9.99〜 のクラウド署名サービスがあるが、カーネルドライバーの Windows Hardware Developer Program 登録・提出要件の代替には使えない。

**本リポジトリでの提出手順:**
1. `cargo xtask package --arch all --release --sign ...` でパッケージを生成し EV 署名する（[packaging.md](packaging.md#signing)）。
2. [packaging/New-CabinetFile.ps1](../../packaging/New-CabinetFile.ps1) で提出用 `.cab` を作成し、EV 証明書で `.cab` に署名する。
3. Partner Center（Windows Hardware Developer Program）へ提出し、Microsoft 署名済みパッケージを取得する。

### 費用構造と維持費

Microsoft 側（Partner Center ハードウェアプログラム登録、Entra ID Free アカウント維持、Attestation Signing / WHQL 申請）の費用は **初期・維持・更新すべて $0（無料）** である。継続費用は外部 CA との EV 証明書契約のみで発生する。

| 項目 | 費用の目安 | 補足 |
| :--- | :--- | :--- |
| **Microsoft 登録・署名申請料** | **$0（回数無制限）** | Partner Center への提出回数による従量課金なし |
| **EV コード署名証明書（必須）** | **$300〜$600 / 年** | 有効期限上限は最大約 15 ヶ月（460 日）。CA・国内窓口により価格差あり（[4 章](#4-ev-コード署名対応-ca-の比較)参照） |
| **USB トークン / クラウド HSM 費** | **$0〜$150** | FIPS 140-2 Level 2 以上のハードウェア保管が必須。トークン送料やクラウド利用料（証明書代に含むプランあり） |
| **ドライバー更新時の追加署名費** | **$0** | 証明書の有効期間内なら何度ビルド・再提出しても無料（一部クラウド HSM の回数課金プランを除く） |

**更新有無による維持費の違い:**

| 運用パターン | 証明書・Microsoft 側の維持費 | 挙動・備考 |
| :--- | :--- | :--- |
| **一度署名して終わり**<br>（以後ドライバーを更新しない） | **$0** | 一度 Microsoft 署名を受けたドライバーは、自社の EV 証明書が期限切れになってもそのまま動作し続ける。<br>将来再改修したくなった時点で、改めて EV 証明書を購入・Partner Center に再登録すればよい。 |
| **継続的に更新する**<br>（バグ修正・OS 対応を続ける） | **$300〜$600 / 年**<br>（CA の EV 証明書更新費） | 新規 `.cab` を提出するには有効な EV 証明書が必要（約 1 年ごとに更新）。物理 USB トークンは 2 年目以降再利用できる CA が多い。 |

※この目的で法人を新設した場合は、ドライバー更新の有無に関わらず法人維持費（[3 章](#3-申請主体の要件と法人形態の比較)）が毎年固定で発生する。

## 3. 申請主体の要件と法人形態の比較

### 個人事業主での申請ハードル

日本の個人事業主のまま EV コード署名証明書と Partner Center 登録を通すのは**原則不可、または極めてハードルが高い**。

* **未登記の個人事業主（開業届＋屋号のみ）**: GMOグローバルサイン・DigiCert・Sectigo 等の主要 CA では原則不可（公的登記簿による組織実在確認が必須のため）。一部海外 CA（SSL.com 等）の `Sole Proprietorship` 枠でも、弁護士・公認会計士・公証人による英語の身元証明レター（Legal Opinion Letter）等を求められることがあり現実的でない。
* **商号登記済みの個人事業主**: 法務局で商号登記（登録免許税 3 万円・毎年の均等割 0 円）を行えば登記事項証明書を取得できるが、**国内大手 CA の多くは EV 対象を法人格（株式会社・合同会社等）に限定している**ほか、Partner Center 側の D-U-N-S 照合等でも詰まりやすい。検討する場合は登記前に必ず申請予定 CA へ事前確認が必要。

### 組織形態の比較

日本国内でドライバー署名を目的に組織を持つ場合、**合同会社（GK）が設立費・審査の確実性の両面で最有力**となる。

| 形態 | 設立人数 | 設立コスト目安 | 毎年の固定維持費 | EV / Partner Center 審査 | 評価・備考 |
| :--- | :---: | :--- | :--- | :---: | :--- |
| **合同会社（GK）** | **1 名〜** | **約 6〜7 万円〜**<br>（登録免許税 6 万円＋電子定款） | **最低 約 7 万円 / 年**<br>（法人住民税均等割）＋決算申告 | **◎ スムーズ** | **最有力。** 株式会社と審査上の差がなく、1 人・最安クラスで設立可能 |
| **株式会社（KK）** | 1 名〜 | 約 20 万円〜<br>（登録免許税 15 万円＋定款認証） | 最低 約 7 万円 / 年＋決算公告・役員重任登記 | **◎ スムーズ** | 署名目的では合同会社より初期・維持の手間が増えるのみ |
| **一般社団法人** | **2 名以上** | 約 11〜12 万円〜<br>（登録免許税 6 万円＋定款認証） | 原則 約 7 万円 / 年<br>※非営利・収益事業なしで自治体減免の余地あり | **○ やや注意** | 1 人で設立不可。外部 DB（D-U-N-S 等）登録率が低く英語・定款確認が長引きやすい |
| **個人事業主（商号登記）** | 1 名 | 約 3 万円（登録免許税） | **0 円** | **△〜× CA 依存** | 国内大手 CA の多くは法人限定。事前確認なしでの登記は非推奨 |
| **海外法人（米国 LLC 等）** | 1 名〜 | $300〜$1,000 程度（州手数料・代行費込） | $150〜$400 / 年 程度（州・Agent 費） | ○（米国基準） | **日本居住者には非推奨。** 日本での外国法人税務・口座・トークン郵送管理が煩雑 |

## 4. EV コード署名対応 CA の比較

### Microsoft 承認済み CA（6 社）の比較

Windows Hardware Developer Program で公式に承認されている EV コード署名 CA は以下の 6 社のみである。

※価格は 1 年契約の目安。既存 HSM 持ち込み（BYO HSM: CloudHSM / クラウド KMS 等）を選ぶ場合、物理トークン代・国際送料が不要な分、通常版と同額〜やや安くなる。

| CA | 通常価格目安（1 年） | 既存 HSM 持ち込み目安 | 秘密鍵の保管方式 | 日本語対応 | 特徴・向いているケース |
| :--- | :--- | :--- | :--- | :---: | :--- |
| **Certum** | **$250〜$400** | —（SimplySign 標準） | **SimplySign（クラウド）** / USB トークン | 英語 | 最安クラス。SimplySign はスマホ認証（TOTP）＋クラウド保管で物理トークン不要 |
| **Sectigo**<br>（旧 Comodo） | **$300〜$500**<br>（国内代理店: 約 71,500〜78,000 円） | **$260〜$320**<br>（海外リセラー） | USB トークン / 既存 HSM | **国内代理店あり** | コスパと実績のバランスが良い。国内購入時はトークン代・送料別建てか総額確認が必要 |
| **SSL.com** | **$300〜$400**<br>＋ eSigner（$100/年〜） | **$349**（eSigner 不要） | **eSigner（クラウド HSM）** / USB / 既存 HSM | 英語 | GitHub Actions 等の **CI/CD 自動署名** に強い。eSigner 利用時は署名回数ティア課金あり |
| **GMO GlobalSign** | **89,700 円（税別）**<br>（国内直販・トークン込） | **89,700 円（税別）**<br>（HSM 版同水準） | USB トークン / 既存 HSM | **完全日本語対応**<br>（日本法人） | 日本法人で審査・サポートまで完結し最もスムーズ |
| **DigiCert** | **$600〜$1,000+**<br>（国内代理店: 約 154,000〜171,300 円） | **$696〜$840**<br>（KeyLocker 版より安価） | USB / **KeyLocker** / 既存 HSM | **日本語対応**<br>（国内窓口あり） | 最も高額だが審査が速く、既存クラウド鍵の受け入れ実績も最も広い |
| **IdenTrust** | 米国向け見積り中心 | 要見積り | USB トークン / HSM | 英語（米国中心） | 米国政府・金融機関向け中心で、日本からの導入では通常候補外 |

### 日本国内 CA の実態と国内購入窓口

* **国内資本 CA の対応状況**: Microsoft 承認 6 社のうち、自社発行で対応している日本系 CA は **GMOグローバルサイン 1 社のみ**。**サイバートラスト**は DigiCert 製品の国内販売代理であり、**セコムトラストシステムズ**は Microsoft の承認 EV CA リスト対象外。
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
| **A. AWS Secrets Manager ＋ CA クラウド HSM**<br>（eSigner / KeyLocker 等） | CA クラウド HSM の認証情報<br>（＋Entra ID 資格情報） | **月 $1 未満**<br>（$0.40/Secret/月） | `windows-latest`<br>CA 専用 CLI / KSP（`signtool` 可） | **◎ 最も現実的。** 鍵管理を CA 側 HSM に任せ、AWS は資格情報管理・CloudTrail 監査・S3 保管を担当。Partner Center API 自動提出とも繋ぎやすい |
| **B. AWS KMS 直接署名** | **秘密鍵本体**（KMS 非対称鍵）<br>＋ 証明書チェーン | **月 $1 / 鍵**<br>＋ API 従量課金 | `windows-latest`<br>**Jsign**（`--storetype AWS`）等 | **△ CA 対応次第。** AWS KMS は標準の Key Attestation ファイルを出力しないため Sectigo 等で通りにくく、**CA（DigiCert / GlobalSign 等）への事前確認が必須**。また `signtool` 前提の `cargo xtask package --sign` に調整が必要 |
| **C. AWS CloudHSM** | **秘密鍵本体**<br>（シングルテナント専用 HSM） | 常時: **約 $1.81/h**（東京・約 $1,300/月）<br>都度起動: 数ドル/回 | VPC 内 **Self-hosted Runner**（EC2）<br>CloudHSM KSP（`signtool` 可） | **× 大掛かり。** プライベートサブネット配置のためホステッドランナーから直結不可。VPC ランナー構築＋署名時のみの HSM 復元・削除自動化が前提 |

> [!TIP]
> * **AWS Signer / AWS Private CA について**: AWS Signer は Lambda / コンテナ / IoT 向けであり Windows EV 署名には非対応。AWS Private CA も Microsoft 承認 CA ではないため公式署名には使えない（Custom Kernel Signers の自前 PKI 用途のみ理論上可能だが月 $400/CA と割高）。
> * **他クラウド KMS の選択肢**: AWS にこだわらず「GitHub Actions から安価なクラウド HSM 鍵を参照する」目的であれば、**Google Cloud KMS（HSM 鍵・月 $1〜$2.5 程度）** や **Azure Key Vault Premium（HSM 鍵・月 $1〜$5 程度）** は CA 向け Key Attestation に標準対応しており、Sectigo や GlobalSign でも標準手順で発行を受けやすい。

### GitHub Actions × AWS 連携のセキュリティ設計原則

1. **OIDC による一時認証**: 静的な `AWS_ACCESS_KEY_ID` 等を GitHub Secrets に置かず、`aws-actions/configure-aws-credentials` で一時クレデンシャルを取得する。
2. **IAM 信頼ポリシーの厳格化**: `sub` 条件を `repo:<owner>/mac-precision-touchpad:environment:release` 等に限定し、通常 CI や PR ビルドからは `kms:Sign` / `secretsmanager:GetSecretValue` を拒否する。
3. **承認ゲートの設置**: GitHub Environments の Required Reviewers を設定し、署名ジョブ実行前に手動承認を必須化する。
4. **監査ログの一元化**: AWS CloudTrail でシークレット取得や `kms:Sign` の実行履歴を記録する。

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
   * **SignPath Foundation** は OSS 向けに無料の HSM コード署名（GitHub Actions 連携）を提供しているが、**OV レベル限定**のためカーネルドライバーの Attestation Signing には使えない。ユーザーモードの `.exe` / `.msi` のみ SignPath で署名し、`.sys` は法人 EV 証明書で別途署名する使い分けが一般的。
4. **テストモード前提への割り切り**
   * 法人維持やスポンサー確保が難しい個人 OSS（開発ビルドや本家 `mac-precision-touchpad` のように個人メンテナー依存で EV 更新がボトルネックになる例）では、テストモード前提とするか、協力法人がついた時点のみ公式署名版を出す形を取っている。

### 本プロジェクトにおける選択肢の整理

| 方針 | 推奨アプローチ | 初期コスト目安 | 年間維持コスト目安 |
| :--- | :--- | :--- | :--- |
| **自前で公式署名版を継続配布する** | 合同会社（GK）設立 ＋ GMOグローバルサイン / Sectigo / SSL.com<br>（＋GitHub Sponsors 等で維持費補助） | 法人設立 約 6〜7 万円<br>＋初年度 EV $300〜$600（国内円建て: 約 71,500〜89,700 円） | 法人均等割 約 7 万円〜<br>＋EV 更新 $300〜$600（国内円建て: 約 71,500〜89,700 円） |
| **自前で 1 回だけ公式署名版を出す** | 既存法人（または新設法人）で EV 1 年契約 → Attestation Signing 取得後に証明書更新停止 | EV 1 年分 $300〜$600（国内円建て: 約 71,500〜89,700 円）<br>（既存法人がある場合） | 証明書維持 **$0**<br>（署名済みバイナリは継続動作） |
| **法人設立コストを避けて配布する** | 既存の法人・スポンサー企業に Partner Center 提出を委託・協力依頼 | 交渉次第 | 交渉次第 |
| **個人利用・開発検証に絞る** | テストモード（`bcdedit /set testsigning on`）または条件を満たす環境で Custom Kernel Signers | **$0** | **$0** |

## 参考リンク

* [Custom kernel signers for App Control for Business | Microsoft Learn](https://learn.microsoft.com/en-us/windows/security/application-security/application-control/app-control-for-business/design/custom-kernel-signers)
* [Register for the Microsoft Windows Hardware Developer Program | Microsoft Learn](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/register-for-the-hardware-program)
* [Driver Code Signing Requirements | Microsoft Learn](https://learn.microsoft.com/windows-hardware/drivers/dashboard/driver-code-signing-requirements)
