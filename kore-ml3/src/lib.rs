//! KORE Layer 23 — Extended ML: LinearRegression, Logistic Regression, KNN, SVM, PCA
//!
//! All algorithms work on raw `&[Vec<f64>]` feature matrices and implement
//! the `kore_core::Estimator` trait for DataBlock compatibility.

// Style only: the index loop stays as written.
#![allow(clippy::needless_range_loop)]

pub mod knn;
pub mod linear;
pub mod logistic;
pub mod metrics;
pub mod pca;
pub mod svm;

pub use knn::KNearestNeighbors;
pub use linear::LinearRegressor;
pub use logistic::LogisticRegressor;
pub use metrics::*;
pub use pca::PCA;
pub use svm::LinearSVM;
