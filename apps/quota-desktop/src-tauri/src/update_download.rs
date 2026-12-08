//! 按资产名合并后台和手动下载；订阅者共享最新进度及同一个结果。

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};

use quota_core::update::{DownloadProgress, DownloadProgressReporter};
use tokio::sync::watch;

use crate::i18n::Lang;

#[derive(Clone, Default)]
struct DownloadSnapshot {
    progress: Option<DownloadProgress>,
    result: Option<Result<String, String>>,
}

type ActiveDownloads = HashMap<String, watch::Receiver<DownloadSnapshot>>;

#[derive(Default)]
pub(crate) struct InstallerDownloads {
    active: Arc<Mutex<ActiveDownloads>>,
}

struct SharedProgress(watch::Sender<DownloadSnapshot>);

impl DownloadProgressReporter for SharedProgress {
    fn report(&self, progress: DownloadProgress) {
        self.0
            .send_modify(|snapshot| snapshot.progress = Some(progress));
    }
}

impl InstallerDownloads {
    pub(crate) async fn request<F, Fut>(
        &self,
        asset_name: String,
        lang: Lang,
        on_progress: impl Fn(DownloadProgress) + Send,
        start: F,
    ) -> Result<String, String>
    where
        F: FnOnce(Arc<dyn DownloadProgressReporter>) -> Fut + Send + 'static,
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        let mut snapshots = {
            let mut active = self.active.lock().unwrap();
            match active
                .get(&asset_name)
                .filter(|job| job.has_changed().is_ok())
            {
                Some(job) => job.clone(),
                None => {
                    let (send, recv) = watch::channel(DownloadSnapshot::default());
                    active.insert(asset_name.clone(), recv.clone());
                    let active = self.active.clone();
                    // 下载归应用所有，不因设置窗口关闭而中止或丢失结果。
                    tokio::spawn(async move {
                        let result = start(Arc::new(SharedProgress(send.clone()))).await;
                        let mut active = active.lock().unwrap();
                        send.send_modify(|snapshot| snapshot.result = Some(result));
                        active.remove(&asset_name);
                    });
                    recv
                }
            }
        };

        let mut previous = None;
        loop {
            // 先读现态再等待更新：手动加入时直接拿到后台进度。
            let snapshot = snapshots.borrow_and_update().clone();
            if snapshot.progress != previous
                && let Some(progress) = snapshot.progress
            {
                on_progress(progress);
                previous = Some(progress);
            }
            if let Some(result) = snapshot.result {
                return result;
            }
            snapshots
                .changed()
                .await
                .map_err(|e| lang.err_update_download(&e))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::{mpsc, oneshot};

    use super::*;

    const ASSET: &str = "QuotaTray_9.8.7_x64-setup.exe";

    fn progress(downloaded_bytes: u64) -> DownloadProgress {
        DownloadProgress {
            downloaded_bytes,
            total_bytes: Some(100),
            bytes_per_second: 10,
        }
    }

    #[tokio::test]
    async fn manual_request_joins_automatic_download_without_restarting_progress() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let downloads = Arc::new(InstallerDownloads::default());
            let requests = Arc::new(AtomicUsize::new(0));
            let (halfway, entered) = oneshot::channel();
            let (finish, resume) = oneshot::channel();
            let automatic = {
                let downloads = downloads.clone();
                let requests = requests.clone();
                tokio::spawn(async move {
                    downloads
                        .request(
                            ASSET.into(),
                            Lang::Zh,
                            |_| {},
                            |reporter| async move {
                                requests.fetch_add(1, Ordering::SeqCst);
                                reporter.report(progress(0));
                                reporter.report(progress(60));
                                halfway.send(()).unwrap();
                                resume.await.unwrap();
                                reporter.report(progress(80));
                                reporter.report(progress(100));
                                Ok(ASSET.into())
                            },
                        )
                        .await
                })
            };
            entered.await.unwrap();

            let (report, mut visible) = mpsc::unbounded_channel();
            let manual = {
                let requests = requests.clone();
                tokio::spawn(async move {
                    downloads
                        .request(
                            ASSET.into(),
                            Lang::Zh,
                            move |value| report.send(value.downloaded_bytes).unwrap(),
                            |reporter| async move {
                                requests.fetch_add(1, Ordering::SeqCst);
                                reporter.report(progress(0));
                                reporter.report(progress(100));
                                Ok(ASSET.into())
                            },
                        )
                        .await
                })
            };
            let first = visible.recv().await.unwrap();
            finish.send(()).unwrap();
            assert_eq!(automatic.await.unwrap().unwrap(), ASSET);
            assert_eq!(manual.await.unwrap().unwrap(), ASSET);

            let mut displayed = vec![first];
            while let Some(value) = visible.recv().await {
                displayed.push(value);
            }
            assert_eq!(
                requests.load(Ordering::SeqCst),
                1,
                "应只有一次下载，手动入口收到的进度：{displayed:?}"
            );
            assert_eq!(displayed[0], 60, "手动入口应从已有进度开始");
            assert_eq!(displayed.last(), Some(&100));
            assert!(displayed.windows(2).all(|pair| pair[0] <= pair[1]));
        })
        .await
        .expect("后台和手动下载应共享结果，不互相等待");
    }

    #[tokio::test]
    async fn failed_download_does_not_block_retrying_the_same_asset() {
        let downloads = InstallerDownloads::default();
        let failed = downloads
            .request(
                ASSET.into(),
                Lang::Zh,
                |_| {},
                |_| async { Err("网络中断".into()) },
            )
            .await;
        assert_eq!(failed, Err("网络中断".into()));

        let retried = downloads
            .request(
                ASSET.into(),
                Lang::Zh,
                |_| {},
                |_| async { Ok(ASSET.into()) },
            )
            .await;
        assert_eq!(retried, Ok(ASSET.into()));
    }
}
