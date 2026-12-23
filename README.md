# Internet Check

A small Windows app that checks your internet connection and the websites you use, then gives you a clear report to share.

## Use it

1. Download `internet-check.zip` from the [latest release](../../releases/latest).
2. Right-click the zip, choose **Extract All**, and open the extracted folder.
3. Double-click `internet-check.exe` and tick the websites you use.
4. Click **Start check**. It takes about a minute.
5. Click **Copy summary** for a short text to paste, or **Show report file** to send the full report.

The app is not signed, so Windows may show "Windows protected your PC". If you trust the download, click **More info**, then **Run anyway**.

Run it while the problem is happening: it only checks that moment. Each run downloads up to 50 MB for the speed test.

## What it checks

- Network adapter and router
- Packet loss, delay and stability
- DNS
- Wi-Fi sign-in pages
- Each website you chose
- Download speed

The report shows where the connection breaks (PC, router, internet or websites), what each problem means and what to do about it.

## Choose the websites

The first time you open the app, it asks which websites you use. Tick them in the list and add any that are missing. **Choose websites** opens the list again whenever your needs change.

## Privacy

- Your choices are saved in `sites.txt` next to the app. Reports are saved there too.
- The app does not read your browser history.
- The app does not send your choices or reports to anyone.
- A report names your chosen websites, network adapter and router's local address. Check it before sharing it publicly.
- To run its tests, the app contacts Cloudflare, Google and Microsoft, along with the websites you chose.

## How the window works

The window is a page served by the app on this PC only (`127.0.0.1`) and protected by a random key. It opens in Microsoft Edge, or in your default browser if Edge is missing. Closing it stops the app.

For scripts, `internet-check.exe --text` runs one check and prints the summary when its output is redirected.

## Build it

Install [Rust](https://rustup.rs) on Windows, then:

```powershell
cargo test
cargo build --release
```

There are no other libraries to install. The websites offered are in `assets/catalog.txt`. The app uses the `curl.exe` included with Windows.
