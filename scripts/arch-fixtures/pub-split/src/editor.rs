pub struct Editor {
    pub doc: Document,
    pub(crate)
    split_plain: u32,
    pub(crate) // a note on the field
    #[allow(dead_code)]
    split_attr: u32,
    #[cfg(feature = "shot")]
    pub(in crate::view)
    /// A doc line between visibility and field.
    split_doc: u32,
    private: u32,
}
