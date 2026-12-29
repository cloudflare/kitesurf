use wind::compiler::bytecode::CodeStats;
use super::handles::{SharedRef, VmLease, VmSwap, discard_parked_vm};
    RealmHandle, V8Realm, build_realm, convert_in, convert_out, drain_in, eval_source_in_owned,
    marshal_in, with_realm,
use crate::js::wind_eval::eval_owned_script;
        let page = build_realm(None)?;
            let realm = build_realm(Some(window.clone()))?;
pub(crate) fn eval_page(src: String, url: Option<&str>) -> Result<JsValue, RuntimeError> {
            vm,
            host,
            src,
            url,
            |vm, host, value| drain_in(vm, host, value).map(|_| ()),
fn prepare_eval(request: EvalRequest) -> Result<Prepared, RuntimeError> {
    let EvalRequest {
        src,
        frame,
        await_promise,
        by_value,
    } = request;
    let (handle, key) = handle_and_key(&frame)?;
        let prepared = prepare_result(vm, host, shared, key, value, await_promise, by_value)?;
fn prepare_call(request: CallRequest) -> Result<Prepared, RuntimeError> {
    let CallRequest {
        fn_src,
        this_v8,
        args_v8,
        frame,
        await_promise,
        by_value,
    } = request;
    let (handle, key) = handle_and_key(&frame)?;
        let wrapped = format!("({fn_src})");
        drop(fn_src);
        let use_global = frame.is_some() && this_v8.is_undefined();
        let mut args = Vec::with_capacity(args_v8.length() as usize);
        for index in 0..args_v8.length() {
        let prepared = prepare_eval(request)?;
        let prepared = prepare_call(request)?;
    let chunk_count = vm.chunks().len();
        let bytes = vm.chunks().get(id).map_or(0, |chunk| chunk.memory_bytes());
        let CodeStats {
            source_texts,
        } = read_realm(&runtime.page, CodeStats::default(), Vm::code_stats);
            "{{\"blocks\":{blocks},\"blocksRun\":{blocks_run},\"sourceTexts\":{source_texts},\"sourceBytes\":{source_bytes},\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,\"storeFailures\":{failures},\"swappedBlocks\":0,\"swappedBytes\":0,\"bytecodeReads\":{reads},\"flushes\":{flushes},\"flushableBlocks\":0,\"forcedRounds\":0,\"packedBytes\":{packed_bytes},\"expandedBytes\":{expanded_bytes},\"icBytes\":{ic_bytes},\"sourceMapBytes\":{source_map_bytes},\"otherBytes\":{other_bytes},\"bodiesSwapped\":0,\"bodyFaults\":{failures},\"bodyRecords\":0,\"bodyRecordBytes\":0,\"bodySkips\":0}}"
