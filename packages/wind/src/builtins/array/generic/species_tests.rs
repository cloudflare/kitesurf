#[test]
fn dense_reads_cover_arguments_and_refuse_unwritable_lengths() {
    assert_eq!(
        eval("(function(){ return Array.prototype.slice.call(arguments, 1).join(); })(1,2,3)"),
        "2,3"
    );
    assert_eq!(
        eval(
            "(function(a,b){ var r=[arguments[0],arguments[1]]; b=7; return r.join()+'|'+[arguments[0],arguments[1]].join(); })(1,2)"
        ),
        "1,2|1,7"
    );
    assert_eq!(
        eval(
            "(function(){ var a=[1,2,3]; Object.defineProperty(a,'length',{writable:false}); try { a.push(4); return 'ok' } catch (e) { return e.name+'|'+a.length } })()"
        ),
        "TypeError|3"
    );
    assert_eq!(
        eval(
            "(function(){ var a=[1,2]; Object.freeze(a); try { a.pop(); return 'ok' } catch (e) { return e.name+'|'+a.length } })()"
        ),
        "TypeError|2"
    );
}

    let snapshot = RealmSnapshot::shared().expect("snapshot");
