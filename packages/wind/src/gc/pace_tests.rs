    // The loop can end between two collections. A young one finds all that is left, unless garbage
    // was taken for old.
    collect_young(&mut heap);
