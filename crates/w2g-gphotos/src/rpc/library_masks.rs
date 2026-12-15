//! Static Protobuf field-mask trees for `GET_LIBRARY_STATE` and `GET_LIBRARY_PAGE_INIT`.

use crate::proto::SpecNode;

const LIB_NODE_1_EMPTY: SpecNode = SpecNode::Msg(&[(1, SpecNode::Empty)]);
const LIB_NODE_2_EMPTY: SpecNode = SpecNode::Msg(&[(2, SpecNode::Empty)]);
const LIB_NODE_1_2_EMPTY: SpecNode = SpecNode::Msg(&[(1, SpecNode::Empty), (2, SpecNode::Empty)]);
const LIB_NODE_3_4_EMPTY: SpecNode = SpecNode::Msg(&[(3, SpecNode::Empty), (4, SpecNode::Empty)]);
const LIB_NODE_1_INT_1: SpecNode = SpecNode::Msg(&[(1, SpecNode::Int(1))]);
const LIB_NODE_2_INT_1: SpecNode = SpecNode::Msg(&[(2, SpecNode::Int(1))]);
const LIB_NODE_2_1_INT_1: SpecNode = SpecNode::Msg(&[(2, LIB_NODE_1_INT_1)]);
const LIB_NODE_2_2_INT_1: SpecNode = SpecNode::Msg(&[(2, LIB_NODE_2_INT_1)]);

const LIB_ITEM_FIELDS_5: SpecNode = SpecNode::Msg(&[
    (1, SpecNode::Empty),
    (2, SpecNode::Empty),
    (3, SpecNode::Empty),
    (4, SpecNode::Empty),
    (5, SpecNode::Empty),
    (7, SpecNode::Empty),
]);

const LIB_ITEM_FIELDS_1: &[(u32, SpecNode)] = &[
    (1, SpecNode::Empty),
    (3, SpecNode::Empty),
    (4, SpecNode::Empty),
    (5, LIB_ITEM_FIELDS_5),
    (6, SpecNode::Empty),
    (7, LIB_NODE_2_EMPTY),
    (15, SpecNode::Empty),
    (16, SpecNode::Empty),
    (17, SpecNode::Empty),
    (19, SpecNode::Empty),
    (20, SpecNode::Empty),
    (
        21,
        SpecNode::Msg(&[
            (5, SpecNode::Msg(&[(3, SpecNode::Empty)])),
            (6, SpecNode::Empty),
        ]),
    ),
    (25, SpecNode::Empty),
    (30, LIB_NODE_2_EMPTY),
    (31, SpecNode::Empty),
    (32, SpecNode::Empty),
    (33, LIB_NODE_1_EMPTY),
    (34, SpecNode::Empty),
    (36, SpecNode::Empty),
    (37, SpecNode::Empty),
    (38, SpecNode::Empty),
    (39, SpecNode::Empty),
    (40, SpecNode::Empty),
    (41, SpecNode::Empty),
];

const LIB_COLLECTION_BASE_1: SpecNode = SpecNode::Msg(&[
    (2, SpecNode::Empty),
    (3, SpecNode::Empty),
    (4, SpecNode::Empty),
    (5, SpecNode::Empty),
    (6, LIB_ITEM_FIELDS_5),
    (7, SpecNode::Empty),
    (8, SpecNode::Empty),
    (10, SpecNode::Empty),
    (12, SpecNode::Empty),
    (
        13,
        SpecNode::Msg(&[(2, SpecNode::Empty), (3, SpecNode::Empty)]),
    ),
    (15, LIB_NODE_1_EMPTY),
    (18, SpecNode::Empty),
]);

const LIB_COLLECTION_SUB_1_3: SpecNode =
    SpecNode::Msg(&[(1, LIB_NODE_1_EMPTY), (3, SpecNode::Empty)]);

const LIB_COLLECTION_BASE_14: SpecNode = SpecNode::Msg(&[(
    1,
    SpecNode::Msg(&[
        (
            1,
            SpecNode::Msg(&[
                (1, SpecNode::Empty),
                (2, SpecNode::Msg(&[(2, LIB_COLLECTION_SUB_1_3)])),
                (
                    3,
                    SpecNode::Msg(&[(4, LIB_COLLECTION_SUB_1_3), (5, LIB_COLLECTION_SUB_1_3)]),
                ),
            ]),
        ),
        (2, SpecNode::Empty),
    ]),
)]);

const LIB_COLLECTION_FIELD_11: SpecNode = SpecNode::Msg(&[(
    1,
    SpecNode::Msg(&[
        (1, SpecNode::Empty),
        (4, SpecNode::Empty),
        (5, SpecNode::Empty),
        (6, SpecNode::Empty),
        (9, SpecNode::Empty),
    ]),
)]);

const LIB_COLLECTION_FIELD_18: SpecNode =
    SpecNode::Msg(&[(1, SpecNode::Empty), (2, LIB_NODE_1_EMPTY)]);

const LIB_COLLECTION_FIELD_20: SpecNode = SpecNode::Msg(&[(2, LIB_NODE_1_2_EMPTY)]);

const LIB_COLLECTION_PAGE_FIELDS: &[(u32, SpecNode)] = &[
    (1, LIB_COLLECTION_BASE_1),
    (4, LIB_NODE_1_EMPTY),
    (9, SpecNode::Empty),
    (11, LIB_COLLECTION_FIELD_11),
    (14, LIB_COLLECTION_BASE_14),
    (17, SpecNode::Empty),
    (18, LIB_COLLECTION_FIELD_18),
    (20, LIB_COLLECTION_FIELD_20),
    (23, SpecNode::Empty),
];

const LIB_COLLECTION_STATE_FIELDS: &[(u32, SpecNode)] = &[
    (1, LIB_COLLECTION_BASE_1),
    (4, LIB_NODE_1_EMPTY),
    (9, SpecNode::Empty),
    (11, LIB_COLLECTION_FIELD_11),
    (14, LIB_COLLECTION_BASE_14),
    (17, SpecNode::Empty),
    (18, LIB_COLLECTION_FIELD_18),
    (20, LIB_COLLECTION_FIELD_20),
    (22, SpecNode::Empty),
    (23, SpecNode::Empty),
    (24, SpecNode::Empty),
];

const LIB_SECTION_3_3_COMMON_27: SpecNode =
    SpecNode::Msg(&[(1, SpecNode::Empty), (2, LIB_NODE_1_EMPTY)]);

const LIB_SECTION_3_3_PAGE_FIELDS: &[(u32, SpecNode)] = &[
    (2, SpecNode::Empty),
    (3, SpecNode::Empty),
    (7, SpecNode::Empty),
    (8, SpecNode::Empty),
    (14, LIB_NODE_1_EMPTY),
    (16, SpecNode::Empty),
    (17, LIB_NODE_2_EMPTY),
    (18, SpecNode::Empty),
    (19, SpecNode::Empty),
    (20, SpecNode::Empty),
    (21, SpecNode::Empty),
    (22, SpecNode::Empty),
    (23, SpecNode::Empty),
    (27, LIB_SECTION_3_3_COMMON_27),
    (29, SpecNode::Empty),
    (30, SpecNode::Empty),
    (31, SpecNode::Empty),
    (32, SpecNode::Empty),
    (34, SpecNode::Empty),
    (37, SpecNode::Empty),
    (38, SpecNode::Empty),
    (39, SpecNode::Empty),
    (41, SpecNode::Empty),
];

const LIB_SECTION_3_3_STATE_FIELDS: &[(u32, SpecNode)] = &[
    (2, SpecNode::Empty),
    (3, SpecNode::Empty),
    (7, SpecNode::Empty),
    (8, SpecNode::Empty),
    (14, LIB_NODE_1_EMPTY),
    (16, SpecNode::Empty),
    (17, LIB_NODE_2_EMPTY),
    (18, SpecNode::Empty),
    (19, SpecNode::Empty),
    (20, SpecNode::Empty),
    (21, SpecNode::Empty),
    (22, SpecNode::Empty),
    (23, SpecNode::Empty),
    (27, LIB_SECTION_3_3_COMMON_27),
    (29, SpecNode::Empty),
    (30, SpecNode::Empty),
    (31, SpecNode::Empty),
    (32, SpecNode::Empty),
    (34, SpecNode::Empty),
    (37, SpecNode::Empty),
    (38, SpecNode::Empty),
    (39, SpecNode::Empty),
    (41, SpecNode::Empty),
    (43, LIB_NODE_1_EMPTY),
    (45, SpecNode::Msg(&[(1, LIB_NODE_1_EMPTY)])),
    (
        46,
        SpecNode::Msg(&[
            (1, SpecNode::Empty),
            (2, SpecNode::Empty),
            (3, SpecNode::Empty),
        ]),
    ),
    (47, SpecNode::Empty),
];

const PRINTING_PROMOTION_SPEC: SpecNode = SpecNode::Msg(&[
    (
        4,
        SpecNode::RepeatedInt(&[2, 1, 6, 8, 10, 15, 18, 13, 17, 19, 14, 20]),
    ),
    (5, SpecNode::Int(6)),
    (6, SpecNode::Int(2)),
    (7, SpecNode::Int(1)),
    (8, SpecNode::Int(2)),
    (11, SpecNode::Int(3)),
    (12, SpecNode::Int(1)),
    (13, SpecNode::Int(3)),
    (15, SpecNode::Int(1)),
    (16, SpecNode::Int(1)),
    (17, SpecNode::Int(1)),
    (18, SpecNode::Int(2)),
]);

const LIB_SECTION_18: SpecNode = SpecNode::Msg(&[(
    169_945_741,
    SpecNode::Msg(&[(1, SpecNode::Msg(&[(1, PRINTING_PROMOTION_SPEC)]))]),
)]);

const LIB_SECTION_19: SpecNode = SpecNode::Msg(&[
    (1, LIB_NODE_1_2_EMPTY),
    (
        2,
        SpecNode::Msg(&[(1, SpecNode::RepeatedInt(&[1, 2, 4, 6, 5, 7]))]),
    ),
    (3, LIB_NODE_1_2_EMPTY),
    (5, LIB_NODE_1_2_EMPTY),
    (6, LIB_NODE_1_EMPTY),
    (7, LIB_NODE_1_2_EMPTY),
    (8, LIB_NODE_1_EMPTY),
]);

pub(crate) const LIB_OUTER_2: SpecNode = SpecNode::Msg(&[
    (
        1,
        SpecNode::Msg(&[(
            1,
            SpecNode::Msg(&[(1, LIB_NODE_1_EMPTY), (2, SpecNode::Empty)]),
        )]),
    ),
    (2, SpecNode::Empty),
]);

const LIB_QUALITY_OPT_NODE: SpecNode = SpecNode::Msg(&[
    (2, SpecNode::Empty),
    (3, SpecNode::Empty),
    (
        4,
        SpecNode::Msg(&[(
            2,
            SpecNode::Msg(&[(1, SpecNode::Int(1)), (2, SpecNode::Int(2))]),
        )]),
    ),
]);

const LIB_FIELD_15_17: SpecNode = SpecNode::Msg(&[(1, SpecNode::Empty), (4, SpecNode::Empty)]);

const LIB_ITEM_9_STATE_LEAF: SpecNode = SpecNode::Msg(&[
    (5, LIB_NODE_1_EMPTY),
    (6, SpecNode::Empty),
    (7, SpecNode::Empty),
]);

const LIB_ITEM_9_PAGE_LEAF: SpecNode =
    SpecNode::Msg(&[(5, LIB_NODE_1_EMPTY), (6, SpecNode::Empty)]);

const LIB_ITEM_9_4_NODE: SpecNode = SpecNode::Msg(&[(1, SpecNode::Msg(&[(2, SpecNode::Empty)]))]);

const LIB_SEC3_14: SpecNode = SpecNode::Msg(&[
    (1, SpecNode::Empty),
    (
        2,
        SpecNode::Msg(&[
            (1, SpecNode::Empty),
            (2, LIB_NODE_1_EMPTY),
            (3, SpecNode::Empty),
            (4, LIB_NODE_1_EMPTY),
        ]),
    ),
    (
        3,
        SpecNode::Msg(&[
            (1, SpecNode::Empty),
            (2, LIB_NODE_1_EMPTY),
            (3, SpecNode::Empty),
            (4, SpecNode::Empty),
        ]),
    ),
]);

const LIB_SEC3_19_PAIR: SpecNode = SpecNode::Msg(&[(2, SpecNode::Empty), (3, SpecNode::Empty)]);

const LIB_SEC3_19_4: SpecNode = SpecNode::Msg(&[(2, SpecNode::Empty)]);

const LIB_AFTER_9_1: SpecNode = SpecNode::Msg(&[(2, LIB_NODE_1_2_EMPTY)]);
const LIB_AFTER_9_2: SpecNode = SpecNode::Msg(&[(3, LIB_NODE_2_INT_1)]);
const LIB_AFTER_12: SpecNode = SpecNode::Msg(&[
    (2, LIB_NODE_1_2_EMPTY),
    (3, LIB_NODE_1_EMPTY),
    (4, SpecNode::Empty),
]);
const LIB_AFTER_15: SpecNode = SpecNode::Msg(&[(3, LIB_NODE_1_INT_1)]);
const LIB_AFTER_20_PROMO: SpecNode = SpecNode::Msg(&[
    (
        1,
        SpecNode::Str("type.googleapis.com/photos.printing.client.PrintingPromotionSyncOptions"),
    ),
    (2, SpecNode::Msg(&[(1, PRINTING_PROMOTION_SPEC)])),
]);
const LIB_STATE_AFTER_20: SpecNode = SpecNode::Msg(&[
    (1, SpecNode::Int(1)),
    (2, SpecNode::Str("")),
    (3, LIB_AFTER_20_PROMO),
]);
const LIB_PAGE_AFTER_20: SpecNode =
    SpecNode::Msg(&[(1, SpecNode::Int(1)), (3, LIB_AFTER_20_PROMO)]);
const LIB_AFTER_21_3: SpecNode = SpecNode::Msg(&[(2, LIB_NODE_1_INT_1), (4, LIB_NODE_2_EMPTY)]);
const LIB_AFTER_21_6: SpecNode = SpecNode::Msg(&[(1, SpecNode::Empty), (2, LIB_NODE_1_EMPTY)]);
const LIB_AFTER_21_10: SpecNode = SpecNode::Msg(&[
    (1, LIB_NODE_1_EMPTY),
    (3, SpecNode::Empty),
    (5, SpecNode::Empty),
    (6, LIB_NODE_1_EMPTY),
    (7, SpecNode::Empty),
    (9, SpecNode::Empty),
    (10, SpecNode::Empty),
]);
const LIB_AFTER_25: SpecNode = SpecNode::Msg(&[
    (
        1,
        SpecNode::Msg(&[(1, SpecNode::Msg(&[(1, LIB_NODE_1_EMPTY)]))]),
    ),
    (2, SpecNode::Empty),
]);

pub(crate) const LIB_STATE_SECTION_3: SpecNode = SpecNode::Msg(&[
    (2, SpecNode::Empty),
    (3, SpecNode::Msg(LIB_SECTION_3_3_STATE_FIELDS)),
    (
        4,
        SpecNode::Msg(&[
            (2, SpecNode::Empty),
            (3, LIB_NODE_1_EMPTY),
            (4, SpecNode::Empty),
            (5, LIB_NODE_1_EMPTY),
        ]),
    ),
    (7, SpecNode::Empty),
    (12, SpecNode::Empty),
    (13, SpecNode::Empty),
    (14, LIB_SEC3_14),
    (15, SpecNode::Empty),
    (16, LIB_NODE_1_EMPTY),
    (18, SpecNode::Empty),
    (
        19,
        SpecNode::Msg(&[
            (4, LIB_SEC3_19_4),
            (6, LIB_SEC3_19_PAIR),
            (7, LIB_SEC3_19_PAIR),
            (8, SpecNode::Empty),
            (9, SpecNode::Empty),
        ]),
    ),
    (20, SpecNode::Empty),
    (22, SpecNode::Empty),
    (24, SpecNode::Empty),
    (25, SpecNode::Empty),
    (26, SpecNode::Empty),
]);

pub(crate) const LIB_STATE_BEFORE_TOKEN: &[(u32, SpecNode)] = &[
    (
        1,
        SpecNode::Msg(&[
            (1, SpecNode::Msg(LIB_ITEM_FIELDS_1)),
            (
                5,
                SpecNode::Msg(&[
                    (
                        2,
                        SpecNode::Msg(&[
                            (
                                2,
                                SpecNode::Msg(&[
                                    (3, SpecNode::Msg(&[(2, SpecNode::Empty)])),
                                    (
                                        4,
                                        SpecNode::Msg(&[
                                            (2, SpecNode::Empty),
                                            (4, SpecNode::Empty),
                                        ]),
                                    ),
                                ]),
                            ),
                            (4, LIB_NODE_2_2_INT_1),
                            (5, LIB_NODE_2_EMPTY),
                            (6, SpecNode::Int(1)),
                        ]),
                    ),
                    (
                        3,
                        SpecNode::Msg(&[
                            (2, LIB_NODE_3_4_EMPTY),
                            (
                                3,
                                SpecNode::Msg(&[
                                    (2, SpecNode::Empty),
                                    (
                                        3,
                                        SpecNode::Msg(&[
                                            (2, SpecNode::Int(1)),
                                            (3, SpecNode::Empty),
                                        ]),
                                    ),
                                ]),
                            ),
                            (4, SpecNode::Empty),
                            (5, LIB_NODE_2_2_INT_1),
                            (7, SpecNode::Empty),
                        ]),
                    ),
                    (4, SpecNode::Msg(&[(2, LIB_NODE_2_EMPTY)])),
                    (
                        5,
                        SpecNode::Msg(&[
                            (
                                1,
                                SpecNode::Msg(&[
                                    (2, LIB_NODE_3_4_EMPTY),
                                    (
                                        3,
                                        SpecNode::Msg(&[
                                            (2, SpecNode::Empty),
                                            (
                                                3,
                                                SpecNode::Msg(&[
                                                    (2, SpecNode::Int(1)),
                                                    (3, SpecNode::Empty),
                                                ]),
                                            ),
                                        ]),
                                    ),
                                ]),
                            ),
                            (3, SpecNode::Int(1)),
                        ]),
                    ),
                ]),
            ),
            (8, SpecNode::Empty),
            (
                9,
                SpecNode::Msg(&[
                    (2, SpecNode::Empty),
                    (3, LIB_NODE_1_2_EMPTY),
                    (
                        4,
                        SpecNode::Msg(&[(
                            1,
                            SpecNode::Msg(&[
                                (
                                    3,
                                    SpecNode::Msg(&[(
                                        1,
                                        SpecNode::Msg(&[
                                            (1, LIB_ITEM_9_STATE_LEAF),
                                            (2, SpecNode::Empty),
                                            (
                                                3,
                                                SpecNode::Msg(&[
                                                    (1, LIB_ITEM_9_STATE_LEAF),
                                                    (2, SpecNode::Empty),
                                                ]),
                                            ),
                                        ]),
                                    )]),
                                ),
                                (4, LIB_ITEM_9_4_NODE),
                            ]),
                        )]),
                    ),
                ]),
            ),
            (11, LIB_QUALITY_OPT_NODE),
            (12, SpecNode::Empty),
            (14, LIB_QUALITY_OPT_NODE),
            (15, LIB_FIELD_15_17),
            (17, LIB_FIELD_15_17),
            (19, LIB_QUALITY_OPT_NODE),
            (21, LIB_NODE_1_EMPTY),
            (22, SpecNode::Empty),
            (23, SpecNode::Empty),
            (24, SpecNode::Empty),
        ]),
    ),
    (2, SpecNode::Msg(LIB_COLLECTION_STATE_FIELDS)),
    (3, LIB_STATE_SECTION_3),
];

pub(crate) const LIB_STATE_AFTER_TOKEN: &[(u32, SpecNode)] = &[
    (7, SpecNode::Int(2)),
    (
        9,
        SpecNode::Msg(&[
            (1, LIB_AFTER_9_1),
            (2, LIB_AFTER_9_2),
            (3, LIB_NODE_2_EMPTY),
            (4, SpecNode::Empty),
            (7, LIB_NODE_1_EMPTY),
            (
                8,
                SpecNode::Msg(&[
                    (1, SpecNode::Int(2)),
                    (2, SpecNode::Str("\x01\x02\x03\x05\x06\x07")),
                ]),
            ),
            (9, SpecNode::Empty),
            (11, LIB_NODE_1_EMPTY),
        ]),
    ),
    (11, SpecNode::RepeatedInt(&[1, 2, 6])),
    (12, LIB_AFTER_12),
    (13, SpecNode::Empty),
    (15, LIB_AFTER_15),
    (18, LIB_SECTION_18),
    (19, LIB_SECTION_19),
    (20, LIB_STATE_AFTER_20),
    (
        21,
        SpecNode::Msg(&[
            (
                2,
                SpecNode::Msg(&[
                    (2, SpecNode::Msg(&[(4, SpecNode::Empty)])),
                    (4, SpecNode::Empty),
                    (5, SpecNode::Empty),
                ]),
            ),
            (3, LIB_AFTER_21_3),
            (5, LIB_NODE_1_EMPTY),
            (6, LIB_AFTER_21_6),
            (
                7,
                SpecNode::Msg(&[
                    (1, SpecNode::Int(2)),
                    (
                        2,
                        SpecNode::Str(
                            "\x01\x07\x08\t\n\r\x0e\x0f\x11\x13\x14\x16\x17-./01:\x06\x18267;>?@A89<GBED",
                        ),
                    ),
                    (3, SpecNode::Str("\x01")),
                ]),
            ),
            (
                8,
                SpecNode::Msg(&[
                    (
                        3,
                        SpecNode::Msg(&[
                            (1, SpecNode::Msg(&[(1, LIB_AFTER_21_3)])),
                            (3, SpecNode::Empty),
                        ]),
                    ),
                    (4, LIB_NODE_1_EMPTY),
                    (5, SpecNode::Msg(&[(1, LIB_AFTER_21_3)])),
                ]),
            ),
            (9, LIB_NODE_1_EMPTY),
            (10, LIB_AFTER_21_10),
            (11, SpecNode::Empty),
            (12, SpecNode::Empty),
            (13, SpecNode::Empty),
            (14, SpecNode::Empty),
            (16, LIB_NODE_1_EMPTY),
        ]),
    ),
    (
        22,
        SpecNode::Msg(&[
            (1, SpecNode::Int(1)),
            (2, SpecNode::Str("107818234414673686888")),
        ]),
    ),
    (25, LIB_AFTER_25),
    (26, SpecNode::Empty),
];

pub(crate) const LIB_PAGE_BEFORE_TOKEN: &[(u32, SpecNode)] = &[
    (
        1,
        SpecNode::Msg(&[
            (1, SpecNode::Msg(LIB_ITEM_FIELDS_1)),
            (
                5,
                SpecNode::Msg(&[
                    (
                        2,
                        SpecNode::Msg(&[
                            (
                                2,
                                SpecNode::Msg(&[(3, LIB_NODE_2_EMPTY), (4, LIB_NODE_2_EMPTY)]),
                            ),
                            (4, LIB_NODE_2_2_INT_1),
                            (5, LIB_NODE_2_EMPTY),
                            (6, SpecNode::Int(1)),
                        ]),
                    ),
                    (
                        3,
                        SpecNode::Msg(&[
                            (2, LIB_NODE_3_4_EMPTY),
                            (
                                3,
                                SpecNode::Msg(&[(2, SpecNode::Empty), (3, LIB_NODE_2_INT_1)]),
                            ),
                            (4, SpecNode::Empty),
                            (5, LIB_NODE_2_2_INT_1),
                            (7, SpecNode::Empty),
                        ]),
                    ),
                    (4, SpecNode::Msg(&[(2, LIB_NODE_2_EMPTY)])),
                    (
                        5,
                        SpecNode::Msg(&[
                            (
                                1,
                                SpecNode::Msg(&[
                                    (2, LIB_NODE_3_4_EMPTY),
                                    (
                                        3,
                                        SpecNode::Msg(&[
                                            (2, SpecNode::Empty),
                                            (3, LIB_NODE_2_INT_1),
                                        ]),
                                    ),
                                ]),
                            ),
                            (3, SpecNode::Int(1)),
                        ]),
                    ),
                ]),
            ),
            (8, SpecNode::Empty),
            (
                9,
                SpecNode::Msg(&[
                    (2, SpecNode::Empty),
                    (3, LIB_NODE_1_2_EMPTY),
                    (
                        4,
                        SpecNode::Msg(&[(
                            1,
                            SpecNode::Msg(&[
                                (
                                    3,
                                    SpecNode::Msg(&[(
                                        1,
                                        SpecNode::Msg(&[
                                            (1, LIB_ITEM_9_PAGE_LEAF),
                                            (2, SpecNode::Empty),
                                            (
                                                3,
                                                SpecNode::Msg(&[
                                                    (1, LIB_ITEM_9_PAGE_LEAF),
                                                    (2, SpecNode::Empty),
                                                ]),
                                            ),
                                        ]),
                                    )]),
                                ),
                                (4, LIB_ITEM_9_4_NODE),
                            ]),
                        )]),
                    ),
                ]),
            ),
            (11, LIB_QUALITY_OPT_NODE),
            (12, SpecNode::Empty),
            (14, LIB_QUALITY_OPT_NODE),
            (15, LIB_FIELD_15_17),
            (17, LIB_FIELD_15_17),
            (19, LIB_QUALITY_OPT_NODE),
            (22, SpecNode::Empty),
            (23, SpecNode::Empty),
        ]),
    ),
    (2, SpecNode::Msg(LIB_COLLECTION_PAGE_FIELDS)),
    (
        3,
        SpecNode::Msg(&[
            (2, SpecNode::Empty),
            (3, SpecNode::Msg(LIB_SECTION_3_3_PAGE_FIELDS)),
            (
                4,
                SpecNode::Msg(&[
                    (2, SpecNode::Empty),
                    (3, SpecNode::Empty),
                    (4, SpecNode::Empty),
                ]),
            ),
            (7, SpecNode::Empty),
            (12, SpecNode::Empty),
            (13, SpecNode::Empty),
            (14, LIB_SEC3_14),
            (15, SpecNode::Empty),
            (16, LIB_NODE_1_EMPTY),
            (18, SpecNode::Empty),
            (
                19,
                SpecNode::Msg(&[
                    (4, LIB_SEC3_19_4),
                    (6, LIB_SEC3_19_PAIR),
                    (7, LIB_SEC3_19_PAIR),
                    (8, SpecNode::Empty),
                ]),
            ),
            (20, SpecNode::Empty),
            (24, SpecNode::Empty),
            (25, SpecNode::Empty),
        ]),
    ),
];

pub(crate) const LIB_PAGE_AFTER_TOKEN: &[(u32, SpecNode)] = &[
    (7, SpecNode::Int(2)),
    (
        9,
        SpecNode::Msg(&[
            (1, LIB_AFTER_9_1),
            (2, LIB_AFTER_9_2),
            (3, LIB_NODE_2_EMPTY),
            (4, SpecNode::Empty),
            (7, LIB_NODE_1_EMPTY),
            (
                8,
                SpecNode::Msg(&[
                    (1, SpecNode::Int(2)),
                    (2, SpecNode::Str("\x01\x02\x03\x05\x06")),
                ]),
            ),
            (9, SpecNode::Empty),
        ]),
    ),
    (11, SpecNode::RepeatedInt(&[1, 2])),
    (12, LIB_AFTER_12),
    (13, SpecNode::Empty),
    (15, LIB_AFTER_15),
    (18, LIB_SECTION_18),
    (19, LIB_SECTION_19),
    (20, LIB_PAGE_AFTER_20),
    (
        21,
        SpecNode::Msg(&[
            (
                2,
                SpecNode::Msg(&[
                    (2, SpecNode::Empty),
                    (4, SpecNode::Empty),
                    (5, SpecNode::Empty),
                ]),
            ),
            (3, LIB_NODE_2_1_INT_1),
            (5, LIB_NODE_1_EMPTY),
            (6, LIB_AFTER_21_6),
            (
                7,
                SpecNode::Msg(&[
                    (1, SpecNode::Int(2)),
                    (
                        2,
                        SpecNode::Str(
                            "\x01\x07\x08\t\n\r\x0e\x0f\x11\x13\x14\x16\x17-./01:\x06\x18267;>?@A89<",
                        ),
                    ),
                    (3, SpecNode::Str("\x01")),
                ]),
            ),
            (
                8,
                SpecNode::Msg(&[
                    (
                        3,
                        SpecNode::Msg(&[(1, SpecNode::Msg(&[(1, LIB_NODE_2_1_INT_1)]))]),
                    ),
                    (4, LIB_NODE_1_EMPTY),
                ]),
            ),
            (9, LIB_NODE_1_EMPTY),
            (10, LIB_AFTER_21_10),
            (11, SpecNode::Empty),
            (12, SpecNode::Empty),
            (13, SpecNode::Empty),
        ]),
    ),
    (22, LIB_NODE_1_2_INT),
    (25, LIB_AFTER_25),
];

const LIB_NODE_1_2_INT: SpecNode = SpecNode::Msg(&[(1, SpecNode::Int(2))]);
