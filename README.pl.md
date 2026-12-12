# KSeF For Geeks

[![crates.io](https://img.shields.io/crates/v/ksef-for-geeks.svg)](https://crates.io/crates/ksef-for-geeks)
[![docs.rs](https://docs.rs/ksef-for-geeks/badge.svg)](https://docs.rs/ksef-for-geeks)
[![CI](https://github.com/bieli/ksef-for-geeks/actions/workflows/ci.yml/badge.svg)](https://github.com/bieli/ksef-for-geeks/actions/workflows/ci.yml)
[![Testy na żywo](https://github.com/bieli/ksef-for-geeks/actions/workflows/live-tests.yml/badge.svg)](https://github.com/bieli/ksef-for-geeks/actions/workflows/live-tests.yml)
![MSRV](https://img.shields.io/badge/MSRV-1.89-blue)
![Licencja](https://img.shields.io/crates/l/ksef-for-geeks.svg)

**🇬🇧 [English documentation → README.md](README.md)**

Terminalowy klient **KSeF 2.0**, czyli Krajowego Systemu e-Faktur. Odbieraj,
czytaj, archiwizuj i wysyłaj faktury oraz zarządzaj tokenami i uprawnieniami
bez odrywania rąk od klawiatury. Interfejs aplikacji jest w języku angielskim.

Zbudowany na bibliotekach [`ksef-rs`](https://crates.io/crates/ksef-rs)
i [Ratatui](https://ratatui.rs).

![Lista otrzymanych faktur: sprzedawca, numer, rodzaj i kwota brutto, z kropką przy fakturach jeszcze niepobranych](docs/screenshots/invoices.png)

> Niezależny projekt open source, niepowiązany z Ministerstwem Finansów.
> Zanim połączysz się z produkcją, wypróbuj go na środowisku TEST.

## Instalacja

Potrzebny jest [Rust](https://rustup.rs) w wersji 1.89 lub nowszej:

```bash
cargo install ksef-for-geeks --locked
```

## Wypróbuj od razu

Bez konta, tokena i certyfikatu:

```bash
ksef-for-geeks --sandbox
```

Polecenie tworzy losową firmę w publicznym środowisku **TEST** systemu KSeF,
loguje się samopodpisaną pieczęcią i wysyła do tej firmy kilka fikcyjnych
faktur.

W sklonowanym repozytorium użyj `cargo run --release -- --sandbox`.

## Co potrafi

| Zakładka | Funkcje | Uprawnienie |
|----------|---------|-------------|
| **Invoices** (faktury) | Otrzymane, wystawione, jako podmiot trzeci i jako podmiot upoważniony. Wyszukiwanie w KSeF, filtr lokalny, czytelny podgląd i XML, porównanie skrótu z KSeF, weryfikacyjny kod QR, zapis XML, CSV, przyrostowa synchronizacja hurtowa | `InvoiceRead` |
| **Send** (wysyłka) | Plik lub katalog z plikami XML faktur FA, sesja interaktywna lub wsadowa, tryb offline, wynik i powód odrzucenia każdej faktury | `InvoiceWrite` |
| **Sessions** (sesje) | Historia wysyłki, status każdej faktury, UPO | `Introspection` lub `InvoiceWrite` |
| **Tokens** (tokeny) | Lista, generowanie i unieważnianie tokenów KSeF | |
| **Permissions** (uprawnienia) | Własne, nadane przez nas i nadane nam. Nadawanie osobie lub firmie, odbieranie | `CredentialsRead` / `CredentialsManage` |
| **Account** (konto) | Sesja, limity API, aktywne logowania | |
| **Log** (dziennik) | Co wydarzyło się od uruchomienia | |

Aplikacja odczytuje uprawnienia sesji z tokena dostępowego. Zakładki, do
których nie masz dostępu, są przekreślone i informują, czego brakuje.

Klawisz `?` pokazuje wszystkie skróty.

## Zrzuty ekranu

Wszystkie powstały w trybie sandbox na środowisku KSeF TEST, z fikcyjnymi
firmami i fakturami.

**Przeczytaj fakturę**, której skrót został porównany z KSeF:

![Czytelny podgląd faktury FA(3): sprzedawca, nabywca, pozycje, VAT i dane do płatności](docs/screenshots/reader.png)

**Zweryfikuj ją w KSeF**, skanując kod QR:

![Kod QR z linkiem weryfikacyjnym KSeF na tle faktury](docs/screenshots/qr.png)

**Wyślij katalog faktur** i zobacz, dlaczego KSeF odrzucił jedną z nich:

![Wynik wysyłki: przyjęte faktury z numerami KSeF i jedna odrzucona z powodu błędnego NIP sprzedawcy](docs/screenshots/send.png)

**Nadaj uprawnienia**, na przykład biuru rachunkowemu:

![Formularz nadający firmie uprawnienia InvoiceRead i InvoiceWrite](docs/screenshots/permissions.png)

## Logowanie

Z menu, **tokenem KSeF** lub **certyfikatem** (XAdES: certyfikat PEM
i niezaszyfrowany klucz PKCS#8; konwersję pliku `.p12` opisuje
[README biblioteki `ksef-rs`](https://github.com/bieli/ksef-rs/blob/main/README.pl.md#podpisem-xades-certyfikatem)).
Albo z pominięciem menu:

```bash
KSEF_TOKEN=... ksef-for-geeks --env prod --nip 5265877635
ksef-for-geeks --profile acme
```

Profile są w pliku `~/.config/ksef-for-geeks/config.toml`. Zapisujesz w nich,
gdzie token *się znajduje*, a nigdy sam token:

```toml
download_dir = "~/Documents/ksef"   # domyślnie: katalog pobranych plików

[[profile]]
name = "acme"
env = "prod"                        # test, demo, prod
context = "5265877635"              # NIP, NIP-XXXXX (identyfikator wewnętrzny) lub NIP-VAT UE
token_command = "pass show ksef/acme"

[[profile]]
name = "acme-ci"
env = "test"
context = "5265877635"
token_env = "ACME_KSEF_TOKEN"

[[profile]]
name = "pieczec"
env = "demo"
context = "5265877635"
cert = "~/keys/cert.pem"
key = "~/keys/key.pem"
```

Jeśli profil nie zawiera żadnej z tych opcji, aplikacja zapyta o token.
Polecenie z `token_command` działa w tle, więc menedżer haseł musi pytać
o hasło w osobnym oknie, a nie w terminalu.

## Lokalne archiwum

KSeF pozwala tylko na około 20 wyszukiwań, 20 eksportów i 64 pobrania na
godzinę, a przyjęte faktury nigdy się nie zmieniają. Dlatego wszystko, co raz
zostało pobrane, jest przechowywane w katalogu
`~/.local/share/ksef-for-geeks/<środowisko>/<kontekst>/` (dostępnym tylko dla
Ciebie) i pozostaje na ekranie, gdy wyszukiwanie się nie powiedzie albo
wyczerpie się limit godzinowy.

**Synchronizacja** (`S`) to sposób na pobranie wszystkiego: używa szyfrowanych
eksportów hurtowych, po jednym żądaniu na maksymalnie 10 000 faktur, i zaczyna
od miejsca, w którym ostatnio skończyła. Przesuwa je tylko do daty, dla której
KSeF gwarantuje kompletność danych, więc nie pomija faktur, które są jeszcze
zapisywane.

## Bezpieczeństwo

* Na PRODUKCJI przed wysyłką trzeba wpisać swój NIP: przyjęte faktury mają moc
  prawną.
* Jeśli połączenie zostanie przerwane w trakcie wysyłki, wynik ma status
  *unknown* (nieznany), a plik nie jest ponownie proponowany do wysłania:
  najpierw sprawdź zakładkę Sessions. Faktury już przyjęte nie są wysyłane
  drugi raz, nawet po ponownym wczytaniu katalogu.
* Tokeny nigdy nie są zapisywane na dysku ani w dzienniku. Wyjście z aplikacji
  kończy sesję KSeF.
* Z tekstów na fakturach usuwane są sekwencje sterujące terminala i znaki
  zmieniające kierunek pisma. Komórki CSV, które arkusz kalkulacyjny
  uruchomiłby jako formułę, są zabezpieczane.

## Ograniczenia

* Czytelny podgląd obejmuje FA(2) i FA(3). Inne schemy (PEF, FA_RR) otwierają
  się jako XML.
* Aplikacja wysyła gotowe pliki XML, ale nie tworzy faktur.
* Nie obsługuje uprawnień dla jednostek podrzędnych i podmiotów unijnych,
  uprawnień pośrednich ani zatwierdzania tokenów wygenerowanych w sesji
  zalogowanej tokenem.
* Kopiowanie używa `wl-copy`, `xclip`, `xsel` lub `pbcopy`, a w razie ich braku
  samego terminala (OSC 52), czego nie każdy terminal obsługuje.

## Rozwój projektu

```bash
cargo test                                                  # offline
cargo test --test live_sandbox -- --ignored --nocapture     # prawdziwy KSeF TEST, bez sekretów
```

Interfejs jest maszyną stanów bez operacji wejścia/wyjścia (`app`: na wejściu
klawisze i zdarzenia, na wyjściu polecenia), `ui` ją rysuje, a `backend` to
jedyny moduł, który komunikuje się z KSeF.

### Wydania

1. Przenieś wpisy z sekcji `Unreleased` w `CHANGELOG.md` do nowej sekcji `## [X.Y.Z] - data` i ustaw `version` w `Cargo.toml` (oraz `Cargo.lock`).
2. Umieść commit na gałęzi `main`, a potem wykonaj `git tag vX.Y.Z && git push origin vX.Y.Z`.
3. Workflow `Release` sprawdza tag, changelog, fmt, clippy i testy, a następnie publikuje na crates.io i tworzy wydanie na GitHubie.

Dane dostępowe do crates.io są opisane na początku pliku `.github/workflows/release.yml`.

## Licencja

Apache-2.0
