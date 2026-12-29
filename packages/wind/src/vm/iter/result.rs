    let shape = shapes.transition_engine(ShapeId::EMPTY, Atom::VALUE, PropertyFlags::DEFAULT);
    shapes.transition_engine(shape, Atom::DONE, PropertyFlags::DEFAULT)
