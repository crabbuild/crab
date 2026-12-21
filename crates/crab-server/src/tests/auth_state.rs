#[derive(Debug)]
pub(crate) struct PausedPut {
    pub(crate) path: object_store::path::Path,
    pub(crate) entered: tokio::sync::oneshot::Sender<()>,
    pub(crate) release: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Debug)]
pub(crate) struct PausedGet {
    pub(crate) path: object_store::path::Path,
    pub(crate) entered: tokio::sync::oneshot::Sender<()>,
    pub(crate) release: tokio::sync::oneshot::Receiver<()>,
}

#[derive(Debug, Default)]
pub(crate) struct Requests {
    pub gets: usize,
    pub ranges: usize,
    pub heads: usize,
    pub puts: usize,
    pub lists: usize,
    pub deletes: usize,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

#[derive(Debug, Default)]
pub(crate) struct DelayedAuth {
    pub(crate) requests: std::sync::Arc<std::sync::Mutex<Requests>>,
    inner: object_store::memory::InMemory,
    pub(crate) next: std::sync::Mutex<Option<PausedPut>>,
    pub(crate) next_create: std::sync::Mutex<Option<PausedPut>>,
    pub(crate) next_create_prefix: std::sync::Mutex<Option<PausedPut>>,
    pub(crate) fail_update_reply: std::sync::Mutex<Option<object_store::path::Path>>,
    pub(crate) fail_create_reply: std::sync::Mutex<Option<object_store::path::Path>>,
    pub(crate) fail_create_reply_prefix: std::sync::Mutex<Option<object_store::path::Path>>,
    pub(crate) fail_delete_reply:
        std::sync::Arc<std::sync::Mutex<Option<object_store::path::Path>>>,
    pub(crate) next_get: std::sync::Mutex<Option<PausedGet>>,
}

impl std::fmt::Display for DelayedAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("delayed auth CAS fixture")
    }
}

#[async_trait::async_trait]
impl object_store::ObjectStore for DelayedAuth {
    async fn put_opts(
        &self,
        path: &object_store::path::Path,
        body: object_store::PutPayload,
        options: object_store::PutOptions,
    ) -> object_store::Result<object_store::PutResult> {
        {
            let mut calls = self.requests.lock().unwrap();
            calls.puts += 1;
            calls.written_bytes += body.content_length() as u64;
        }
        let paused = {
            let mut next = self.next.lock().unwrap();
            if matches!(&options.mode, object_store::PutMode::Update(_))
                && next.as_ref().is_some_and(|paused| paused.path == *path)
            {
                next.take()
            } else {
                None
            }
        };
        let paused = paused.or_else(|| {
            let mut next = self.next_create.lock().unwrap();
            if matches!(&options.mode, object_store::PutMode::Create)
                && next.as_ref().is_some_and(|gate| gate.path == *path)
            {
                next.take()
            } else {
                None
            }
        });
        let paused = paused.or_else(|| {
            let mut next = self.next_create_prefix.lock().unwrap();
            if matches!(&options.mode, object_store::PutMode::Create)
                && next
                    .as_ref()
                    .is_some_and(|gate| path.prefix_match(&gate.path).is_some())
            {
                next.take()
            } else {
                None
            }
        });
        if let Some(paused) = paused {
            paused.entered.send(()).unwrap();
            paused.release.await.unwrap();
        }
        let fail_prefix = matches!(&options.mode, object_store::PutMode::Create) && {
            let mut next = self.fail_create_reply_prefix.lock().unwrap();
            if next
                .as_ref()
                .is_some_and(|prefix| path.prefix_match(prefix).is_some())
            {
                next.take();
                true
            } else {
                false
            }
        };
        let fail_reply = matches!(&options.mode, object_store::PutMode::Create) && {
            let mut next = self.fail_create_reply.lock().unwrap();
            if next.as_ref().is_some_and(|selected| selected == path) {
                next.take();
                true
            } else {
                false
            }
        };
        let fail_update = matches!(&options.mode, object_store::PutMode::Update(_)) && {
            let mut next = self.fail_update_reply.lock().unwrap();
            if next.as_ref().is_some_and(|selected| selected == path) {
                next.take();
                true
            } else {
                false
            }
        };
        // The gate precedes the provider's conditional update, not its reply.
        let result = self.inner.put_opts(path, body, options).await;
        if result.is_ok() && (fail_reply || fail_prefix || fail_update) {
            return Err(object_store::Error::Generic {
                store: "auth fixture",
                source: Box::new(std::io::Error::other("committed PUT reply was lost")),
            });
        }
        result
    }

    async fn put_multipart_opts(
        &self,
        path: &object_store::path::Path,
        options: object_store::PutMultipartOptions,
    ) -> object_store::Result<Box<dyn object_store::MultipartUpload>> {
        self.inner.put_multipart_opts(path, options).await
    }

    async fn get_opts(
        &self,
        path: &object_store::path::Path,
        options: object_store::GetOptions,
    ) -> object_store::Result<object_store::GetResult> {
        let head = options.head;
        let range = options.range.is_some();
        let result = self.inner.get_opts(path, options).await;
        {
            let mut calls = self.requests.lock().unwrap();
            if head {
                calls.heads += 1;
            } else {
                calls.gets += 1;
                calls.ranges += usize::from(range);
                if let Ok(response) = &result {
                    calls.read_bytes += response.range.end - response.range.start;
                }
            }
        }
        let paused = {
            let mut next = self.next_get.lock().unwrap();
            if next.as_ref().is_some_and(|paused| paused.path == *path) {
                next.take()
            } else {
                None
            }
        };
        if let Some(paused) = paused {
            // InMemory has already cloned the exact body/metadata. Deliver that
            // old authority snapshot only after the competing CAS completes.
            paused.entered.send(()).unwrap();
            paused.release.await.unwrap();
        }
        result
    }

    fn delete_stream(
        &self,
        paths: futures_util::stream::BoxStream<
            'static,
            object_store::Result<object_store::path::Path>,
        >,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::path::Path>>
    {
        use futures_util::StreamExt;
        let calls = self.requests.clone();
        let lost = self.fail_delete_reply.clone();
        self.inner
            .delete_stream(
                paths
                    .inspect(move |_| calls.lock().unwrap().deletes += 1)
                    .boxed(),
            )
            .map(move |result| {
                let path = result?;
                let mut pending = lost.lock().unwrap();
                if pending.as_ref() == Some(&path) {
                    pending.take();
                    return Err(object_store::Error::Generic {
                        store: "auth fixture",
                        source: Box::new(std::io::Error::other("committed DELETE reply was lost")),
                    });
                }
                Ok(path)
            })
            .boxed()
    }

    fn list(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> futures_util::stream::BoxStream<'static, object_store::Result<object_store::ObjectMeta>>
    {
        self.requests.lock().unwrap().lists += 1;
        self.inner.list(prefix)
    }

    async fn list_with_delimiter(
        &self,
        prefix: Option<&object_store::path::Path>,
    ) -> object_store::Result<object_store::ListResult> {
        self.requests.lock().unwrap().lists += 1;
        self.inner.list_with_delimiter(prefix).await
    }

    async fn copy_opts(
        &self,
        from: &object_store::path::Path,
        to: &object_store::path::Path,
        options: object_store::CopyOptions,
    ) -> object_store::Result<()> {
        self.inner.copy_opts(from, to, options).await
    }
}
