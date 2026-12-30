module \$latch #(
	parameter INVERTED = 0
) (
	input E, D,
	output Q
);
	LDCE #(.IS_G_INVERTED(INVERTED != 0)) _TECHMAP_REPLACE_ (.G(E), .GE(1'b1), .CLR(1'b0), .D(D), .Q(Q));
endmodule
