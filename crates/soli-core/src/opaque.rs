//! Opaque host-owned payload wrappers carried inside `Value` variants
//! (`QueryBuilder`, `Image`, `ImagePlan`, `Xml`) so `soli-core` does not
//! depend on the image, XML-stream, or ORM crates.

use std::any::Any;
use std::cell::{Ref, RefCell, RefMut};
use std::fmt;
use std::rc::Rc;

/// Shared mutable opaque payload (`Rc<RefCell<dyn Any>>`), used for
/// `Value::QueryBuilder`, `Value::Image`, `Value::ImagePlan`, and `Value::Xml`.
#[derive(Clone)]
pub struct OpaqueCell(pub Rc<RefCell<dyn Any>>);

impl OpaqueCell {
    #[inline]
    pub fn new<T: 'static>(value: T) -> Self {
        Self(Rc::new(RefCell::new(value)))
    }

    #[inline]
    pub fn borrow_as<T: 'static>(&self) -> Ref<'_, T> {
        Ref::map(self.0.borrow(), |any| {
            any.downcast_ref::<T>()
                .expect("soli-core: OpaqueCell type mismatch")
        })
    }

    #[inline]
    pub fn try_borrow_as<T: 'static>(&self) -> Option<Ref<'_, T>> {
        let guard = self.0.borrow();
        if guard.is::<T>() {
            Some(Ref::map(guard, |any| any.downcast_ref::<T>().unwrap()))
        } else {
            None
        }
    }

    #[inline]
    pub fn borrow_mut_as<T: 'static>(&self) -> RefMut<'_, T> {
        RefMut::map(self.0.borrow_mut(), |any| {
            any.downcast_mut::<T>()
                .expect("soli-core: OpaqueCell type mismatch")
        })
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for OpaqueCell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpaqueCell(..)")
    }
}

/// Shared immutable opaque payload (`Rc<dyn Any>`), used for `Value::Xml`.
#[derive(Clone)]
pub struct OpaqueRc(pub Rc<dyn Any>);

impl OpaqueRc {
    #[inline]
    pub fn new<T: 'static>(value: T) -> Self {
        Self(Rc::new(value))
    }

    #[inline]
    pub fn downcast_ref<T: 'static>(&self) -> Option<&T> {
        self.0.downcast_ref::<T>()
    }

    #[inline]
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for OpaqueRc {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("OpaqueRc(..)")
    }
}
