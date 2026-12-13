use super::{BrushExtensions, Builtin, ExecutionContext, ExecutionResult, OpenFile};
use brush_core::builtins::{
    ContentOptions, ContentType, Invocation, ParseArgs, Registration, UsageError,
};
use brush_core::{CommandArg, Error, ErrorKind};
use std::sync::LazyLock;

static READ: LazyLock<Registration<BrushExtensions>> = LazyLock::new(|| {
    brush_builtins::default_builtins(brush_builtins::BuiltinSet::BashMode)
        .remove("read")
        .expect("BashMode includes read")
});

pub(super) struct PipeRead(Vec<CommandArg>);

impl ParseArgs for PipeRead {
    fn content(name: &str, kind: ContentType, options: &ContentOptions) -> Result<String, Error> {
        READ.content(name, kind, options)
    }

    fn parse(invocation: Invocation<'_>) -> Result<Self, UsageError> {
        let name = invocation.name().into();
        Ok(Self(
            std::iter::once(name)
                .chain(invocation.into_args())
                .collect(),
        ))
    }
}

impl Builtin<BrushExtensions> for PipeRead {
    type Error = Error;

    async fn execute(
        self,
        context: ExecutionContext<'_, BrushExtensions>,
    ) -> Result<ExecutionResult, Error> {
        // Include redirected descriptors (`read -u`), without parsing read's options twice.
        if !context
            .iter_fds()
            .any(|(_, fd)| matches!(fd, OpenFile::PipeReader(_)))
        {
            return READ.execute(context, self.0).await;
        }

        // A blocking pipe read must not pin the interpreter's cancellation/timeout
        // future. Give the blocking worker the actual shell (not subshell state),
        // then restore it, including variable assignments on partial input/EOF.
        let original = context.shell;
        let placeholder = original.clone();
        let mut shell = std::mem::replace(original, placeholder);
        let (shell, result) = tokio::task::spawn_blocking(move || {
            let ctx = ExecutionContext::new(&mut shell, context.command_name, context.params);
            let result = tokio::runtime::Handle::current().block_on(READ.execute(ctx, self.0));
            (shell, result)
        })
        .await
        .map_err(|err| ErrorKind::TaskError(Box::new(err)))?;
        *original = shell;
        result
    }
}
