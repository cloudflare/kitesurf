/// The `$` reference marker in a replacement template.
const DOLLAR: u16 = b'$' as u16;
        shape = vm
            .heap
            .shapes
            .transition_engine(shape, atom, PFlags::DEFAULT);
pub(super) fn dict_of(vm: &Vm, id: Oid) -> Option<&DictObject> {
pub(super) fn is_native(vm: &Vm, value: V, func: NFn) -> bool {
pub(super) fn protocol(vm: &mut Vm) -> RegExpProtocol {
    // The lookups behind `exec`, `flags` and the flag getters that scripts can replace or
    // observe. While all of them are built in, skipping them changes nothing a script can see.
    if let Some((place, raw_li, number)) = last_index(vm, id) {
        let (_, data, flags) = regexp_data(vm, rx)?;
        let tracked = flags.0 & (Flags::GLOBAL | Flags::STICKY) != 0;
        if let Some(value) =
            exec_simple_array(vm, id, place, raw_li, tracked, input, number, &data, flags)?
        {
            return Ok(value);
    match exec_raw(vm, host, rx, input)? {
        Some(matched) => build_match_array(vm, host, input, &matched),
        None => Ok(V::NULL),
fn template_is_plain(strings: &mut crate::string::StringArena, template: Sid) -> R<bool> {
    Ok(match strings.try_read(template)? {
    })
}

/// legacy statics and the packed match array. `None` asks the caller to run its fallback.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn exec_simple_array(
    vm: &mut Vm,
    id: Oid,
    place: LastIndex,
    raw_li: V,
    tracked: bool,
    input: Sid,
    number: f64,
    data: &RegExpData,
    flags: Flags,
) -> R<Option<V>> {
    let start = if tracked { length_of(number) } else { 0 };
            store_last_index_direct(vm, id, place, raw_li, 0)?;
        return Ok(Some(V::NULL));
    engine::exec_simple_cached(
        id,
        data,
        flags,
    )
pub(super) enum Part {
pub(super) type Parts = SmallVec<[Part; 4]>;
#[derive(Clone, Copy)]
pub(super) enum Units<'a> {
    Bytes(&'a [u8]),
    Wide(&'a [u16]),
}

impl Units<'_> {
    fn len(self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Wide(units) => units.len(),
        }
    }

    fn get(self, at: usize) -> Option<u16> {
        match self {
            Self::Bytes(bytes) => bytes.get(at).copied().map(u16::from),
            Self::Wide(units) => units.get(at).copied(),
        }
    }

    fn dollar_from(self, at: usize) -> Option<usize> {
        match self {
            Self::Bytes(bytes) => bytes[at..].iter().position(|&unit| unit == DOLLAR as u8),
            Self::Wide(units) => units[at..].iter().position(|&unit| unit == DOLLAR),
        }
    }
}

fn reference(t: Units<'_>, dollar: usize, groups: usize, named: bool) -> Option<(Part, usize)> {
    let unit = |at: usize| t.get(at);
            let mut units = Vec::new();
            let mut next = after;
            loop {
                let unit = t.get(next)?;
                if unit == 0x3E {
                    break;
                }
                units.push(unit);
                next += 1;
            }
            let name = crate::names::from_units(&units);
            Some((Part::Named(name), next + 1))
pub(super) fn parts_of(template: Units<'_>, groups: usize, named: bool) -> Parts {
    while let Some(offset) = template.dollar_from(at) {
    fn for_input(input: Text<'_>) -> R<Self> {
            Text::Latin1(bytes) => TextBuilder::try_with_capacity(bytes.len())?,
        Ok(Self { text, copied: 0 })
        self.text.try_push_text(text)
        if self.text.try_push_primitive(&vm.heap.strings, value)? {
            return Ok(());
        }
        let id = to_str(vm, host, value)?;
        self.text.try_push_string(&vm.heap.strings, id)
        let text = vm.heap.strings.try_read(input)?;
        self.keep(text, &(end..end))?;
        Ok(sv(self.text.try_finish(&mut vm.heap.strings)?))
        let mut out = Output::for_input(vm.heap.strings.try_read(input)?)?;
        with_callback_dyn(
            vm,
            host,
            function,
            V::UNDEFINED,
            &mut |vm, host, replacer| {
                    let roots = vm.heap.roots.len();
                    out.keep(vm.heap.strings.try_read(input)?, &matched.range)?;
                    vm.heap.roots.truncate(roots);
                }
                Ok(())
            },
        )?;
        let mut out = Output::for_input(vm.heap.strings.try_read(input)?)?;
                    out.keep(vm.heap.strings.try_read(input)?, range)?;
    let parts = {
        let (_, text) = vm.heap.strings.try_read_pair(input, template)?;
        match text {
            Text::Latin1(bytes) => parts_of(Units::Bytes(bytes), groups, named),
            Text::Utf16(units) => parts_of(Units::Wide(units), groups, named),
            Text::Wide(wide) => parts_of(Units::Wide(&wide.try_to_vec()?), groups, named),
        }
    let (text, template) = vm.heap.strings.try_read_pair(input, template)?;
    let mut out = Output::for_input(text)?;
        vm.heap.strings.try_read_pair(input, template)?
    let parts = {
        let (_, text) = vm.heap.strings.try_read_pair(input, template)?;
        match text {
            Text::Latin1(bytes) => parts_of(Units::Bytes(bytes), 0, false),
            Text::Utf16(units) => parts_of(Units::Wide(units), 0, false),
            Text::Wide(wide) => parts_of(Units::Wide(&wide.try_to_vec()?), 0, false),
        }
    let (text, template) = vm.heap.strings.try_read_pair(input, template)?;
    let mut out = Output::for_input(text)?;
        let ranges_only = match replacement {
            Replacement::Template(t) => template_is_plain(&mut vm.heap.strings, t)?,
            Replacement::Function(_) => false,
        };
        && template_is_plain(&mut vm.heap.strings, template)?
