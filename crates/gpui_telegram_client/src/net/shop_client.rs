//! Canonical async HTTP client for Fabushi Shop / Goods ("商品" / `/api/v1/fabushi/shop/*`).

use std::fmt;

use gpui_telegram_proto::fabushi_shop_contracts::{
    CreateShopGoodsRequest, DeleteShopGoodsResponse, ShopGoodsListQuery, ShopGoodsListResponse,
    ShopGoodsMutationResponse, UpdateShopGoodsRequest,
};
use reqwest::Method;

use crate::net::http_client::{HttpClient, HttpClientError};
use crate::net::http_helpers::percent_encode_rfc3986;

/// Typed client wrapper for `/api/v1/fabushi/shop/*` endpoints.
#[derive(Clone)]
pub struct ShopClient {
    http: HttpClient,
}

impl fmt::Debug for ShopClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShopClient")
            .field("base_url", &self.http.base_url)
            .finish()
    }
}

impl ShopClient {
    pub fn new(http: HttpClient) -> Self {
        Self { http }
    }

    pub async fn list_goods(
        &self,
        token: &str,
        query: &ShopGoodsListQuery,
    ) -> Result<ShopGoodsListResponse, HttpClientError> {
        let path = build_shop_goods_list_path(query);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn get_goods(
        &self,
        token: &str,
        goods_id: &str,
    ) -> Result<ShopGoodsMutationResponse, HttpClientError> {
        let goods_id = validate_shop_goods_id(goods_id)?;
        let path = build_shop_goods_item_path(goods_id);
        self.http
            .request_json(Method::GET, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn create_goods(
        &self,
        token: &str,
        req: &CreateShopGoodsRequest,
    ) -> Result<ShopGoodsMutationResponse, HttpClientError> {
        self.http
            .request_json(
                Method::POST,
                "/api/v1/fabushi/shop/goods",
                Some(token),
                Some(req),
            )
            .await
    }

    pub async fn update_goods(
        &self,
        token: &str,
        goods_id: &str,
        req: &UpdateShopGoodsRequest,
    ) -> Result<ShopGoodsMutationResponse, HttpClientError> {
        let goods_id = validate_shop_goods_id(goods_id)?;
        let path = build_shop_goods_item_path(goods_id);
        self.http
            .request_json(Method::PUT, &path, Some(token), Some(req))
            .await
    }

    pub async fn delete_goods(
        &self,
        token: &str,
        goods_id: &str,
    ) -> Result<DeleteShopGoodsResponse, HttpClientError> {
        let goods_id = validate_shop_goods_id(goods_id)?;
        let path = build_shop_goods_item_path(goods_id);
        self.http
            .request_json(Method::DELETE, &path, Some(token), None::<&()>)
            .await
    }

    pub async fn update_visibility(
        &self,
        token: &str,
        goods_id: &str,
        visibility: gpui_telegram_proto::moderation_contracts::ContentVisibility,
    ) -> Result<
        gpui_telegram_proto::moderation_contracts::UpdateContentVisibilityResponse,
        HttpClientError,
    > {
        self.http
            .update_shop_goods_visibility(token, goods_id, visibility)
            .await
    }
}

fn validate_shop_goods_id(goods_id: &str) -> Result<&str, HttpClientError> {
    let trimmed = goods_id.trim();
    if trimmed.is_empty() {
        return Err(HttpClientError::Api {
            status: 400,
            message: "Shop goods_id cannot be empty".to_string(),
        });
    }
    Ok(trimmed)
}

pub(crate) fn build_shop_goods_list_path(query: &ShopGoodsListQuery) -> String {
    let mut query_parts = Vec::new();
    if let Some(status) = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query_parts.push(format!("status={}", percent_encode_rfc3986(status)));
    }
    if let Some(category) = query
        .category
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query_parts.push(format!("category={}", percent_encode_rfc3986(category)));
    }
    if let Some(seller_actor_id) = query
        .seller_actor_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query_parts.push(format!(
            "seller_actor_id={}",
            percent_encode_rfc3986(seller_actor_id)
        ));
    }
    if let Some(seller_bot_id) = query
        .seller_bot_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query_parts.push(format!(
            "seller_bot_id={}",
            percent_encode_rfc3986(seller_bot_id)
        ));
    }
    if let Some(q) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        query_parts.push(format!("q={}", percent_encode_rfc3986(q)));
    }
    if let Some(limit) = query.limit {
        query_parts.push(format!("limit={limit}"));
    }
    if let Some(offset) = query.offset {
        query_parts.push(format!("offset={offset}"));
    }
    if query_parts.is_empty() {
        "/api/v1/fabushi/shop/goods".to_string()
    } else {
        format!("/api/v1/fabushi/shop/goods?{}", query_parts.join("&"))
    }
}

pub(crate) fn build_shop_goods_item_path(goods_id: &str) -> String {
    format!(
        "/api/v1/fabushi/shop/goods/{}",
        percent_encode_rfc3986(goods_id.trim())
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    use axum::extract::{Path, Query};
    use axum::http::{HeaderMap, header};
    use axum::routing::get;
    use axum::{Json, Router};
    use gpui_telegram_proto::fabushi_shop_contracts::{
        FabushiShopGoodsDto, FabushiShopGoodsStatus,
    };
    use tokio::net::TcpListener;

    #[test]
    fn shop_client_paths_encode_query_and_goods_ids() {
        assert_eq!(
            build_shop_goods_list_path(&ShopGoodsListQuery::default()),
            "/api/v1/fabushi/shop/goods"
        );
        assert_eq!(
            build_shop_goods_list_path(&ShopGoodsListQuery {
                status: Some("   ".to_string()),
                category: Some("".to_string()),
                seller_actor_id: Some(" \t ".to_string()),
                seller_bot_id: Some("".to_string()),
                q: Some("  ".to_string()),
                limit: None,
                offset: None,
            }),
            "/api/v1/fabushi/shop/goods"
        );

        let full_query = ShopGoodsListQuery {
            status: Some(" on_sale ".to_string()),
            category: Some("digital/ebooks".to_string()),
            seller_actor_id: Some("bot:600001".to_string()),
            seller_bot_id: Some("600001".to_string()),
            q: Some("rust & 手册".to_string()),
            limit: Some(20),
            offset: Some(40),
        };
        assert_eq!(
            build_shop_goods_list_path(&full_query),
            "/api/v1/fabushi/shop/goods?status=on_sale&category=digital%2Febooks&seller_actor_id=bot%3A600001&seller_bot_id=600001&q=rust%20%26%20%E6%89%8B%E5%86%8C&limit=20&offset=40"
        );

        assert_eq!(
            build_shop_goods_item_path("fgoods_01"),
            "/api/v1/fabushi/shop/goods/fgoods_01"
        );
        assert_eq!(
            build_shop_goods_item_path(" fgoods:a/b?c#d "),
            "/api/v1/fabushi/shop/goods/fgoods%3Aa%2Fb%3Fc%23d"
        );
    }

    #[tokio::test]
    async fn shop_client_rejects_empty_goods_id_upfront() {
        let client = ShopClient::new(HttpClient::new("http://127.0.0.1:1".to_string()));
        for bad_id in ["", "   "] {
            match client.get_goods("tok_shop", bad_id).await {
                Err(HttpClientError::Api { status: 400, .. }) => {}
                other => panic!("expected 400 for get_goods(`{bad_id}`), got {other:?}"),
            }
            match client
                .update_goods("tok_shop", bad_id, &UpdateShopGoodsRequest::default())
                .await
            {
                Err(HttpClientError::Api { status: 400, .. }) => {}
                other => panic!("expected 400 for update_goods(`{bad_id}`), got {other:?}"),
            }
            match client.delete_goods("tok_shop", bad_id).await {
                Err(HttpClientError::Api { status: 400, .. }) => {}
                other => panic!("expected 400 for delete_goods(`{bad_id}`), got {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn shop_client_crud_routes_roundtrip() {
        let app = Router::new()
            .route(
                "/api/v1/fabushi/shop/goods",
                get(
                    |headers: HeaderMap, Query(params): Query<HashMap<String, String>>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_shop")
                        );
                        assert_eq!(params.get("status").map(String::as_str), Some("on_sale"));
                        assert_eq!(params.get("category").map(String::as_str), Some("digital"));
                        assert_eq!(
                            params.get("seller_actor_id").map(String::as_str),
                            Some("bot:600001")
                        );
                        assert_eq!(
                            params.get("seller_bot_id").map(String::as_str),
                            Some("600001")
                        );
                        assert_eq!(params.get("q").map(String::as_str), Some("rust handbook"));
                        assert_eq!(params.get("limit").map(String::as_str), Some("10"));
                        assert_eq!(params.get("offset").map(String::as_str), Some("5"));
                        Json(ShopGoodsListResponse {
                            goods: vec![FabushiShopGoodsDto {
                                id: "fgoods_local:42".to_string(),
                                title: "Rust Handbook".to_string(),
                                price_cents: 1990,
                                status: FabushiShopGoodsStatus::OnSale,
                                ..Default::default()
                            }],
                            total: 1,
                        })
                    },
                )
                .post(
                    |headers: HeaderMap, Json(req): Json<CreateShopGoodsRequest>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_shop")
                        );
                        Json(ShopGoodsMutationResponse {
                            goods: FabushiShopGoodsDto {
                                id: "fgoods_local:42".to_string(),
                                title: req.title,
                                description: req.description,
                                price_cents: req.price_cents,
                                currency: req.currency,
                                stock: req.stock,
                                status: req.status.unwrap_or(FabushiShopGoodsStatus::OnSale),
                                category: req.category.unwrap_or_else(|| "general".to_string()),
                                ..Default::default()
                            },
                        })
                    },
                ),
            )
            .route(
                "/api/v1/fabushi/shop/goods/{id}",
                get(|headers: HeaderMap, Path(id): Path<String>| async move {
                    assert_eq!(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok_shop")
                    );
                    assert_eq!(id, "fgoods_local:42");
                    Json(ShopGoodsMutationResponse {
                        goods: FabushiShopGoodsDto {
                            id,
                            title: "Rust Handbook".to_string(),
                            price_cents: 1990,
                            status: FabushiShopGoodsStatus::OnSale,
                            ..Default::default()
                        },
                    })
                })
                .put(
                    |headers: HeaderMap,
                     Path(id): Path<String>,
                     Json(req): Json<UpdateShopGoodsRequest>| async move {
                        assert_eq!(
                            headers
                                .get(header::AUTHORIZATION)
                                .and_then(|v| v.to_str().ok()),
                            Some("Bearer tok_shop")
                        );
                        assert_eq!(id, "fgoods_local:42");
                        Json(ShopGoodsMutationResponse {
                            goods: FabushiShopGoodsDto {
                                id,
                                title: req.title.unwrap_or_else(|| "Rust Handbook".to_string()),
                                price_cents: req.price_cents.unwrap_or(1990),
                                stock: req.stock.unwrap_or(0),
                                status: req.status.unwrap_or(FabushiShopGoodsStatus::SoldOut),
                                ..Default::default()
                            },
                        })
                    },
                )
                .delete(|headers: HeaderMap, Path(id): Path<String>| async move {
                    assert_eq!(
                        headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok()),
                        Some("Bearer tok_shop")
                    );
                    assert_eq!(id, "fgoods_local:42");
                    Json(DeleteShopGoodsResponse { id, deleted: true })
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = ShopClient::new(HttpClient::new(format!("http://{addr}")));

        let list = client
            .list_goods(
                "tok_shop",
                &ShopGoodsListQuery {
                    status: Some("on_sale".to_string()),
                    category: Some("digital".to_string()),
                    seller_actor_id: Some("bot:600001".to_string()),
                    seller_bot_id: Some("600001".to_string()),
                    q: Some("rust handbook".to_string()),
                    limit: Some(10),
                    offset: Some(5),
                },
            )
            .await
            .expect("list_goods");
        assert_eq!(list.total, 1);
        assert_eq!(list.goods.len(), 1);
        assert_eq!(list.goods[0].id, "fgoods_local:42");

        let created = client
            .create_goods(
                "tok_shop",
                &CreateShopGoodsRequest {
                    title: "Rust Handbook".to_string(),
                    description: "Systems engineering guide".to_string(),
                    price_cents: 1990,
                    stock: 25,
                    category: Some("digital".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("create_goods");
        assert_eq!(created.goods.id, "fgoods_local:42");
        assert_eq!(created.goods.price_cents, 1990);
        assert_eq!(created.goods.stock, 25);

        let fetched = client
            .get_goods("tok_shop", "fgoods_local:42")
            .await
            .expect("get_goods");
        assert_eq!(fetched.goods.id, "fgoods_local:42");
        assert_eq!(fetched.goods.title, "Rust Handbook");

        let updated = client
            .update_goods(
                "tok_shop",
                "fgoods_local:42",
                &UpdateShopGoodsRequest {
                    price_cents: Some(1590),
                    stock: Some(0),
                    status: Some(FabushiShopGoodsStatus::SoldOut),
                    ..Default::default()
                },
            )
            .await
            .expect("update_goods");
        assert_eq!(updated.goods.price_cents, 1590);
        assert_eq!(updated.goods.status, FabushiShopGoodsStatus::SoldOut);

        let deleted = client
            .delete_goods("tok_shop", "fgoods_local:42")
            .await
            .expect("delete_goods");
        assert_eq!(deleted.id, "fgoods_local:42");
        assert!(deleted.deleted);

        srv.abort();
    }
}
