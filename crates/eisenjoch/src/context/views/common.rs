macro_rules! define_view {
    ($name:ident, $id_type:ty) => {
        #[derive(Clone, Copy)]
        pub struct $name<'a> {
            pub(super) ctx: &'a Context,
            pub(super) id: $id_type,
        }

        impl<'a> $name<'a> {
            pub(crate) fn new(ctx: &'a Context, id: $id_type) -> Self {
                Self { ctx, id }
            }

            #[inline]
            pub fn id(&self) -> $id_type {
                self.id
            }
        }

        impl std::ops::Deref for $name<'_> {
            type Target = $id_type;
            #[inline]
            fn deref(&self) -> &$id_type {
                &self.id
            }
        }

        impl PartialEq for $name<'_> {
            fn eq(&self, other: &Self) -> bool {
                self.id == other.id
            }
        }
        impl Eq for $name<'_> {}

        impl std::hash::Hash for $name<'_> {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
                self.id.hash(state);
            }
        }

        impl PartialEq<$id_type> for $name<'_> {
            fn eq(&self, other: &$id_type) -> bool {
                self.id == *other
            }
        }
        impl PartialEq<$name<'_>> for $id_type {
            fn eq(&self, other: &$name<'_>) -> bool {
                *self == other.id
            }
        }

        impl From<$name<'_>> for $id_type {
            fn from(v: $name<'_>) -> $id_type {
                v.id
            }
        }
        impl From<&$name<'_>> for $id_type {
            fn from(v: &$name<'_>) -> $id_type {
                v.id
            }
        }
    };
}

pub(super) use define_view;
