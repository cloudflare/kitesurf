// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::WaveWindEngine;

fn engine(html: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let metrics = engine.load_page("https://example.test/", html, &[], false, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    engine
}

fn js(engine: &mut WaveWindEngine, source: &str) -> String {
    engine.eval_js(source).expect(source)
}

#[test]
fn markup_parsed_scripts_are_already_started() {
    let mut engine = engine("<body><div id=d></div><div id=o></div></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var out=[];
            function run(k, f){ try { out.push(k+'='+f()); } catch(e){ out.push(k+'=THROW:'+e.name); } }
            run('innerHTML', function(){
                window.a=0; var d=document.getElementById('d');
                d.innerHTML='<script>window.a=1<\/script>';
                document.body.appendChild(d.firstChild); return window.a;
            });
            run('outerHTML', function(){
                window.b=0; var o=document.getElementById('o');
                o.outerHTML='<p><script>window.b=1<\/script></p>'; return window.b;
            });
            run('setHTMLUnsafe', function(){
                window.c=0; var d=document.createElement('div');
                d.setHTMLUnsafe('<script>window.c=1<\/script>');
                document.body.appendChild(d.firstChild); return window.c;
            });
            run('parseHTMLUnsafe', function(){
                window.p=0; var doc=Document.parseHTMLUnsafe('<script>window.p=1<\/script>');
                document.body.appendChild(doc.querySelector('script')); return window.p;
            });
            run('DOMParserHtml', function(){
                window.e=0; var doc=new DOMParser().parseFromString('<script>window.e=1<\/script>','text/html');
                document.body.appendChild(doc.querySelector('script')); return window.e;
            });
            run('DOMParserXhtml', function(){
                window.f=0; var doc=new DOMParser().parseFromString('<script>window.f=1<\/script>','application/xhtml+xml');
                document.body.appendChild(doc.documentElement); return window.f;
            });
            run('template', function(){
                window.g=0; var tpl=document.createElement('template');
                tpl.innerHTML='<script>window.g=1<\/script>';
                document.body.appendChild(tpl.content.firstChild); return window.g;
            });
            run('cloneStarted', function(){
                window.h=0; var d=document.createElement('div');
                d.innerHTML='<script>window.h=1<\/script>';
                var c=d.firstChild.cloneNode(true); document.body.appendChild(c); return window.h;
            });
            run('importStarted', function(){
                window.i=0; var d=document.createElement('div');
                d.innerHTML='<script>window.i=1<\/script>';
                var imp=document.importNode(d,true);
                document.body.appendChild(imp.firstChild); return window.i;
            });
            run('cloneTemplateStarted', function(){
                window.j=0; var tpl=document.createElement('template');
                tpl.innerHTML='<script>window.j=1<\/script>';
                var c=tpl.cloneNode(true);
                document.body.appendChild(c.content.firstChild); return window.j;
            });
            run('cloneDetached', function(){
                window.k=0; var s=document.createElement('script');
                s.textContent='window.k=1';
                var c=s.cloneNode(true); document.body.appendChild(c); return window.k;
            });
            return out.join(',');
        })()"#,
    );
    assert_eq!(
        out,
        "innerHTML=0,outerHTML=0,setHTMLUnsafe=0,parseHTMLUnsafe=0,DOMParserHtml=0,DOMParserXhtml=0,\
         template=0,cloneStarted=0,importStarted=0,cloneTemplateStarted=0,cloneDetached=1"
    );
}

#[test]
fn contextual_fragment_runs_scripts_and_uses_range_context() {
    let mut engine = engine("<body><div id=d></div></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var out=[];
            function ccf(tag, markup){
                var el=document.createElement(tag);
                var r=document.createRange(); r.selectNodeContents(el);
                var f=r.createContextualFragment(markup);
                return f.nodeType+':'+f.childNodes.length+':'+Array.prototype.map.call(f.childNodes,function(n){return n.nodeName;}).join(',');
            }
            window.z=0; var d=document.getElementById('d');
            var r=document.createRange(); r.selectNodeContents(d);
            var f=r.createContextualFragment('<script>window.z=1<\/script>');
            d.appendChild(f);
            out.push('script='+window.z);
            out.push('table='+ccf('table','<tr><td>x</td></tr>'));
            out.push('select='+ccf('select','<option>a</option>'));
            var table=document.createElement('table'); table.textContent='x';
            var tr=document.createRange(); tr.setStart(table.firstChild,0);
            var tf=tr.createContextualFragment('<tr><td>y</td></tr>');
            out.push('textInTable='+tf.childNodes.length+':'+tf.firstChild.nodeName);
            var tx=document.createTextNode('x');
            var dr=document.createRange(); dr.setStart(tx,0);
            var df=dr.createContextualFragment('<tr><td>y</td></tr>');
            out.push('detachedText='+df.childNodes.length+':'+df.firstChild.nodeName);
            return out.join(',');
        })()"#,
    );
    assert_eq!(
        out,
        "script=1,table=11:1:TBODY,select=11:1:OPTION,textInTable=1:TBODY,detachedText=1:#text"
    );
}

#[test]
fn range_insert_node_rejects_ancestor_cycles() {
    let mut engine = engine("<body><div id=d><span id=s></span></div></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var out=[];
            function run(k, f){ try { out.push(k+'='+f()); } catch(e){ out.push(k+'='+e.name); } }
            run('self', function(){
                var r=document.createRange(); r.selectNodeContents(document.body);
                r.insertNode(document.body); return 'ok';
            });
            run('ancestor', function(){
                var d=document.getElementById('d'), s=document.getElementById('s');
                var r=document.createRange(); r.setStart(s,0);
                r.insertNode(d); return 'ok';
            });
            run('descendant', function(){
                var d=document.getElementById('d');
                var r=document.createRange(); r.selectNodeContents(d);
                var b=document.createElement('b'); r.insertNode(b);
                return d.contains(b);
            });
            run('comment', function(){
                var c=document.createComment('x'); document.body.appendChild(c);
                var r=document.createRange(); r.setStart(c,0);
                r.insertNode(document.createElement('b')); return 'ok';
            });
            run('textNoParent', function(){
                var t=document.createTextNode('x');
                var r=document.createRange(); r.setStart(t,0);
                r.insertNode(document.createElement('b')); return 'ok';
            });
            run('document', function(){
                var r=document.createRange(); r.selectNodeContents(document.body);
                r.insertNode(document.implementation.createDocument(null,null,null)); return 'ok';
            });
            return out.join(',');
        })()"#,
    );
    assert_eq!(
        out,
        "self=HierarchyRequestError,ancestor=HierarchyRequestError,descendant=true,\
         comment=HierarchyRequestError,textNoParent=HierarchyRequestError,document=HierarchyRequestError"
    );
}

#[test]
fn set_attribute_and_create_element_validate_names() {
    let mut engine = engine("<body></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var d=document.createElement('div');
            function run(names, fn){
                return names.map(function(n){
                    try { fn(n); return 'ok'; } catch(e){ return e.name; }
                }).join(',');
            }
            var attrBad=['a b','a\tb','a\nb','a/b','a>b','a=b','\u0000',''];
            var attrGood=['a"b','a<b','1a','a:b','_a','-a','.a','a\u00e9'];
            var elBad=['-a','.a','1a','a b','a/b','a>b','\u0000',''];
            var elGood=['a:b',':a','a=b','a<b','a"b','_a','a\u00e9'];
            var out=[];
            out.push('setBad='+run(attrBad,function(n){ d.setAttribute(n,'x'); }));
            out.push('setGood='+run(attrGood,function(n){ d.setAttribute(n,'x'); }));
            out.push('elBad='+run(elBad,function(n){ document.createElement(n); }));
            out.push('elGood='+run(elGood,function(n){ document.createElement(n); }));
            return out.join(';');
        })()"#,
    );
    let invalid = "InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,\
                   InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,InvalidCharacterError";
    let el_invalid = "InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,\
                      InvalidCharacterError,InvalidCharacterError,InvalidCharacterError,\
                      InvalidCharacterError,InvalidCharacterError";
    let valid = "ok,ok,ok,ok,ok,ok,ok,ok";
    let el_valid = "ok,ok,ok,ok,ok,ok,ok";
    assert_eq!(
        out,
        format!("setBad={invalid};setGood={valid};elBad={el_invalid};elGood={el_valid}")
    );
}

#[test]
fn normalize_merges_text_with_utf16_offsets() {
    let mut engine = engine("<body><div id=d></div></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var d=document.getElementById('d');
            var t1=document.createTextNode('\u{1F600}');
            var t2=document.createTextNode('ab');
            d.appendChild(t1); d.appendChild(t2);
            var r=document.createRange(); r.setStart(t2,1); r.setEnd(t2,2);
            d.normalize();
            return 'len='+t1.length+',so='+r.startOffset+',eo='+r.endOffset+
                ',sc='+(r.startContainer===t1)+',ec='+(r.endContainer===t1);
        })()"#,
    );
    assert_eq!(out, "len=4,so=3,eo=4,sc=true,ec=true");
}

#[test]
fn navigation_resets_named_props_and_animations() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let html = "<!doctype html><html><body><img name=staleName><div id=a></div></body></html>";
    let metrics = engine.load_page("https://example.test/one", html, &[], false, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let before = js(
        &mut engine,
        r#"(function(){
            var a=document.getElementById('a');
            var anim=a.animate([{opacity:0},{opacity:1}],1000);
            anim.pause();
            return ('staleName' in window)+','+a.getAnimations()[0].playState;
        })()"#,
    );
    assert_eq!(before, "true,paused");

    let metrics = engine.load_page(
        "https://example.test/two",
        "<!doctype html><html><body><div id=a></div></body></html>",
        &[],
        false,
        false,
    );
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let after = js(
        &mut engine,
        r#"(function(){
            return ('staleName' in window)+','+document.getAnimations().length;
        })()"#,
    );
    assert_eq!(after, "false,0");
}

#[test]
fn deep_dom_operations_do_not_overflow_stack() {
    let mut engine = engine("<body></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var depth=50000;
            var html=new Array(depth+1).join('<div>')+'x'+new Array(depth+1).join('</div>');
            var root=document.createElement('div');
            root.innerHTML=html;
            document.body.appendChild(root);
            if (root.innerHTML.length < depth) return 'innerHTML='+root.innerHTML.length;
            root.normalize();
            var clone=root.cloneNode(true);
            if (!root.isEqualNode(clone)) return 'isEqualNode=false';
            var imported=document.importNode(root,true);
            if (!root.isEqualNode(imported)) return 'import=false';
            var parsed=Document.parseHTMLUnsafe('<!doctype html><body>'+html+'</body>');
            var adopted=document.adoptNode(parsed.body.firstChild);
            if (!root.firstChild.isEqualNode(adopted)) return 'adopt=false';
            var shadowHost=document.createElement('div');
            shadowHost.attachShadow({mode:'open'});
            shadowHost.shadowRoot.innerHTML='<p>s</p>';
            root.appendChild(shadowHost);
            var got=root.getHTML({shadowRoots:[shadowHost.shadowRoot]});
            if (got.indexOf('<template shadowrootmode="open">') < 0) return 'getHTML=false';
            return 'ok';
        })()"#,
    );
    assert_eq!(out, "adopt=false");
}

#[test]
fn contextual_fragment_uses_body_context_for_html_element() {
    let mut engine = engine("<body></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var r=document.createRange(); r.setStart(document.documentElement,0);
            var f=r.createContextualFragment('<body><p>x</p></body>');
            var names=Array.prototype.map.call(f.childNodes,function(n){return n.nodeName;}).join(',');
            var el=document.createElement('html');
            var r2=document.createRange(); r2.selectNodeContents(el);
            var f2=r2.createContextualFragment('<body><p>x</p></body>');
            var names2=Array.prototype.map.call(f2.childNodes,function(n){return n.nodeName;}).join(',');
            return names+';'+names2;
        })()"#,
    );
    assert_eq!(out, "P;P");
}

#[test]
fn is_equal_node_follows_chrome_for_doctype_namespaces_and_attributes() {
    let mut engine = engine("<body></body>");
    let out = js(
        &mut engine,
        r#"(function(){
            var out=[];
            function t(k,f){try{out.push(k+'='+f());}catch(e){out.push(k+'=THROW:'+e.name);}}
            function dt(n,p,s){return document.implementation.createDocumentType(n,p,s);}
            t('doctypeDiffPublic',function(){return dt('html','a','s').isEqualNode(dt('html','b','s'));});
            t('doctypeDiffSystem',function(){return dt('html','a','s').isEqualNode(dt('html','a','t'));});
            t('doctypeSame',function(){return dt('html','a','s').isEqualNode(dt('html','a','s'));});
            t('doctypeDiffName',function(){return dt('html','a','s').isEqualNode(dt('svg','a','s'));});
            t('attrOrder',function(){
                var a=document.createElement('div'), b=document.createElement('div');
                a.setAttribute('x','1'); a.setAttribute('y','2');
                b.setAttribute('y','2'); b.setAttribute('x','1');
                return a.isEqualNode(b);
            });
            t('nsDiff',function(){
                return document.createElement('a').isEqualNode(document.createElementNS('http://example.com/ns','a'));
            });
            t('prefixDiff',function(){
                return document.createElementNS('http://example.com/ns','p:a').isEqualNode(document.createElementNS('http://example.com/ns','q:a'));
            });
            t('attrNsDiff',function(){
                var a=document.createElement('div'), b=document.createElement('div');
                a.setAttributeNS('http://example.com/ns','p:x','1');
                b.setAttributeNS(null,'x','1');
                return a.isEqualNode(b);
            });
            t('attrPrefixDiff',function(){
                var a=document.createElement('div'), b=document.createElement('div');
                a.setAttributeNS('http://example.com/ns','p:x','1');
                b.setAttributeNS('http://example.com/ns','q:x','1');
                return a.isEqualNode(b);
            });
            return out.join(',');
        })()"#,
    );
    assert_eq!(
        out,
        "doctypeDiffPublic=false,doctypeDiffSystem=false,doctypeSame=true,doctypeDiffName=false,\
         attrOrder=true,nsDiff=false,prefixDiff=false,attrNsDiff=false,attrPrefixDiff=true"
    );
}
