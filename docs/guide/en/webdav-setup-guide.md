# Sync desktop quotas with Nutstore

All enabled desktop entries are included: built-in providers, templates and scripts. Android reads their latest successful results without signing in to these services. Enable uploads on only one computer.

Update your phone first, then your computer. The phone can still read older snapshots. Until your next upload, it shows the provider or query type and numbers repeated entries in snapshot order. You do not need to pair again.

Desktop entry names are encrypted together with the provider or query type, quota values, recognized units, reset times and query times. Keep secrets out of entry names. Credentials, script code, template settings and raw responses stay on the computer. Unknown unit labels are omitted, but their numeric values are kept.

## 1. Get an app password in Nutstore

### Windows: Find the QuotaTray app password

Sign in to the [Nutstore client](https://www.jianguoyun.com/s/downloads), open **Settings** (设置), scroll down to **Third-party apps** (第三方应用管理) and click **Manage** (管理) on the right.

![Third-party apps and Manage in Nutstore for Windows](assets/bundle/jianguoyun-04-windows-manage.png)

**Already authorized QuotaTray**? Find QuotaTray and click **Copy** (复制) on the right of the **App password** (应用密码) row. The two buttons above copy the server URL and account instead. You do not need a new password.

**First time only**: Click **Add app password** (添加应用密码), name it `QuotaTray`, then follow the prompts to generate and copy the app password.

![Add app password button in Nutstore](assets/bundle/jianguoyun-05-windows-add.png)

> Keep the app password in a password manager. Never use your Nutstore website password or share the app password.

### Phone: Manage access in the Nutstore app

Sign in to the Nutstore app and open **Settings → Third-party apps** (设置 → 第三方应用管理). You can create a separate app password for your phone so you can revoke its access independently.

### No button to add a password on the website?

Sign in to [Nutstore](https://www.jianguoyun.com/). Open the account menu at the top right and select **Account information** (账户信息).

![Account information in Nutstore](assets/bundle/jianguoyun-01-account.jpg)

Select **Security** (安全选项) and find **Third-party apps** (第三方应用管理).

![Security tab in Nutstore](assets/bundle/jianguoyun-02-security.jpg)

![Nutstore website instructions to use the client](assets/bundle/jianguoyun-03-webdav-client.jpg)

If this section only offers **Download client**, install and sign in to Nutstore, then link the app under **Settings → Third-party apps** in the client. You do not need a password generation button on the website.

[Official WebDAV instructions](https://help.jianguoyun.com/?p=2064)

## 2. Upload from your computer

Go to **Settings → Network & sync → Set up sync**. Nutstore uses `https://dav.jianguoyun.com/dav/`. Enter your Nutstore account and app password.

Generate and save a separate random **sync passphrase** of at least 16 characters. Both devices need this same passphrase. It encrypts the snapshot and cannot be displayed again.

Choose **Test connection**. This only checks access to the directory. No existing snapshot is needed. It does not test the sync passphrase or write access. To test without uploading, stop here and close the dialog.

When ready, choose **Enable upload**. QuotaTray writes `QuotaTray/quota-v1.bin` when a desktop entry has data. Run a successful query first if necessary. Automatic uploads batch queries about five minutes apart. Use **Manage sync → Upload now** to send sooner.

## 3. Pair the phone

![Nutstore pairing in QuotaTray for Android](assets/bundle/webdav-pair-en.webp)

Use the same settings on Android with your phone’s app password and the same sync passphrase. Choose **Pair and read**. Check remaining quotas and the computer query time on Accounts. Returning to the app reads the snapshot again. You can also tap **Refresh snapshot**.

If Antigravity has multiple pools, tap a pool tab to see its 5-hour and weekly quotas together. After renaming an entry on your computer, choose **Manage sync → Upload now**, then refresh on your phone.

> When either device is offline, the time stays unchanged. Even past a reset, values reflect the last computer query.

## Other WebDAV servers and recovery

- Use an existing HTTPS folder with a trusted certificate and no credentials in the URL. Both devices need Basic auth, PROPFIND and GET. The computer also needs MKCOL and PUT.
- Missing snapshot? Check the folder and upload from the computer first. For access errors, check the app password and permissions.
- Lost passphrase? Disable both devices, move the old cloud file aside and pair again with a new passphrase. Disabling removes only local pairing and snapshots. Revoke the app password for a lost device in Nutstore.
