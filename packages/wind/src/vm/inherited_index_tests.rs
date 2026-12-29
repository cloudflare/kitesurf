            "return Object.freeze(Object.setPrototypeOf([0, 1], Object.defineProperty({}, 1, { set: () => log.push(0) })))",
